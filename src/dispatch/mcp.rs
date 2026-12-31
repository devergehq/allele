//! `Allele --mcp-serve` — the stdio MCP server (DEV-415).
//!
//! Runs the *same binary* as a JSON-RPC 2.0 server on stdin/stdout, proxying
//! every tool call to the running app over the control socket. Registered in
//! `~/.claude.json` as:
//!
//! ```json
//! { "command": "/Applications/Allele.app/Contents/MacOS/Allele",
//!   "args": ["--mcp-serve"] }
//! ```
//!
//! Same binary rather than a second one so there is no extra artifact to ship,
//! no PATH to get wrong, and no way for the two halves to drift out of version
//! with each other.
//!
//! This process opens **no window**. It is a client of the running Allele, and
//! if none is running it says so: `connect()` fails immediately and the caller
//! gets `allele_not_running` rather than a timeout. That is the whole reason
//! the transport is a socket.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use serde_json::{json, Value};

use super::protocol::{ErrorCode, Response};
use super::server::socket_path;

/// MCP protocol revision this server implements.
const PROTOCOL_VERSION: &str = "2025-06-18";

/// Take over the process as an MCP server when `--mcp-serve` was passed, and
/// never return; otherwise do nothing and let the app launch normally.
///
/// Checked before any GUI setup: this mode must open no window. It is a client
/// of a *running* Allele, not a second one.
///
/// `root` is the data root [`crate::paths::launch_root`] resolved from
/// `--sandbox`, `--home` and `ALLELE_HOME`, and fixing it here is what points
/// the control socket at the instance the caller asked for. Before DEV-943 this
/// ran above that decision, so a client launched with `--sandbox` reached the
/// *live* app: the socket resolved against the default root, and nothing in the
/// reply said which instance had answered. Taken by reference because an
/// ordinary launch comes through here too and should not pay for a clone.
pub fn exit_if_serving(root: &Option<PathBuf>) {
    if !std::env::args().any(|arg| arg == "--mcp-serve") {
        return;
    }
    // Before anything can write to stdout. Stdout is the JSON-RPC frame
    // stream here, and one stray log line desynchronises the client's parser
    // — a failure that looks like a malformed server rather than a log.
    crate::errors::init_tracing_stderr();
    // Then the root, before `serve()` resolves a single path. Only the line
    // above may come first, and only because it writes to stderr.
    crate::paths::init(root.clone());
    std::process::exit(serve());
}

/// Run the server until stdin closes. Returns the process exit code.
fn serve() -> i32 {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();

    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(&line) else {
            continue; // unparseable frame; MCP has no way to attribute it
        };

        // Notifications carry no id and must not be answered at all.
        let Some(id) = req.get("id").cloned() else {
            continue;
        };
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or(json!({}));

        let body = match method {
            "initialize" => Ok(json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "allele", "version": env!("CARGO_PKG_VERSION") },
            })),
            "tools/list" => Ok(json!({ "tools": tool_definitions() })),
            "tools/call" => call_tool(&params),
            _ => Err(format!("unknown method: {method}")),
        };

        let response = match body {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err(message) => json!({
                "jsonrpc": "2.0", "id": id,
                "error": { "code": -32603, "message": message },
            }),
        };

        if writeln!(stdout, "{response}").is_err() || stdout.flush().is_err() {
            break;
        }
    }
    0
}

pub(crate) fn tool_definitions() -> Value {
    json!([
        {
            "name": "allele_projects_list",
            "description": "List allele projects a session can be created in.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false },
        },
        {
            "name": "allele_machines_list",
            "description":
                "This Mac and the user's paired Macs, for choosing where a new session runs. \
                 For each: its name (give it as `machine` to allele_sessions_create), and \
                 `refusal` when it would take no session for this project now, with the reason. \
                 `offer` says how busy it is: sessions that agents started and the limit, \
                 sessions started in the last 5 minutes, processor use, memory pressure, free \
                 disk in bytes, and what the project's last ready check found. A value that is \
                 missing couldn't be measured. Asking starts and reserves nothing.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project": { "type": "string", "description": "Project name or id." },
                },
                "required": ["project"],
                "additionalProperties": false,
            },
        },
        {
            "name": "allele_sessions_list",
            "description":
                "List allele sessions with their state and their `reply_to` address. Use this \
                 rather than ListAgents for both: ListAgents collapses every state into \
                 idle/busy, so a session blocked on a permission prompt is indistinguishable \
                 there from one that has finished — and it resolves names against the Claude \
                 Code *process* name, which is not the allele session name shown in the \
                 sidebar. `reply_to` is a `uds:` address derived from the session's process: \
                 pass it straight to SendMessage. It survives renaming and cannot collide. \
                 A session finds its own address by looking up its own session_id here; \
                 ListAgents does not list self. Each session also carries its `group` — \
                 the sidebar group it sits in, or null — so a dispatcher can tell its own \
                 workers apart without keeping a map of session ids to the work it sent. \
                 Sessions on the user's paired Macs are listed too, each with its `machine`; \
                 the other tools here work on them by session_id, but SendMessage doesn't, so \
                 they have no `reply_to`. `unreachable` means that Mac isn't connected and \
                 the state is the last known.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false },
        },
        {
            "name": "allele_sessions_status",
            "description":
                "State of one allele session, and its `reply_to` address. `awaiting_input` \
                 means it is blocked on a permission prompt and nobody is coming unless a \
                 human acts; `state_age_secs` says how long it has been that way. `reply_to` \
                 is a `uds:` address usable directly as SendMessage's `to` — use it instead \
                 of resolving `name`, which addresses the process name rather than this one. \
                 `group` is the sidebar group the session sits in, or null. `machine` is the \
                 paired Mac it is on, absent for this one. The error machine_unreachable \
                 means that Mac isn't connected, not that the session is gone. \
                 session_not_listed means that Mac no longer lists it: look there before \
                 you start another.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "The allele session id — the only durable identity. \
                                        Names are stable in practice; SendMessage refs are not.",
                    },
                },
                "required": ["session_id"],
                "additionalProperties": false,
            },
        },
        {
            "name": "allele_sessions_create",
            "description":
                "Create an allele session and send it an initial prompt. Returns the session \
                 id, the name allele minted (which may differ from the one requested), and \
                 `reply_to` — a `uds:` address you can pass straight to SendMessage. Use \
                 `reply_to`, not `name`: names resolve against the Claude Code process name, \
                 which is fixed at spawn and is not the allele session name. You do NOT need \
                 to tell the new session how to reach you — allele injects your own address \
                 into its prompt automatically. It starts on this Mac unless you name another \
                 in `machine`, or say `auto` there and Allele chooses; `chosen_because` then says \
                 why. On another Mac it has no `reply_to`: follow it with \
                 allele_sessions_status and write to it with allele_sessions_prompt. It has \
                 only what is pushed; `missing_there` names what isn't. If the answer says it \
                 may have started, look in allele_sessions_list before you create another. A \
                 start that fails is never moved to another Mac.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project": { "type": "string", "description": "Project name or id." },
                    "name": { "type": "string", "description": "Requested session name." },
                    "prompt": {
                        "type": "string",
                        "description": "Sent to the agent once it is up. Prefer a short \
                                        orientation and an artifact URL over a long brief.",
                    },
                    "orchestration": {
                        "type": "string",
                        "enum": ["full", "startup_only", "nothing"],
                        "description": "How much of the project's setup to run. Defaults to \
                                        nothing: the session gets its own workspace and branch \
                                        and starts no startup command, no drawer terminals and \
                                        no preview. Pass startup_only when the work needs the \
                                        project's startup command — a provisioned database, \
                                        say — before its tests will run, or full to also open \
                                        the drawer terminals and preview.",
                    },
                    "group": {
                        "type": "string",
                        "description": "Optional sidebar group to place the session in, so a \
                                        dispatcher's workers sit together instead of scattered \
                                        through every other session in the project. Free text, \
                                        trimmed, at most 40 characters. Matched ignoring case \
                                        against the project's existing groups, and the first \
                                        spelling that project saw is the one shown — so \
                                        'Review' passed into a project that already has \
                                        'review' joins it rather than creating a second group. \
                                        Omit it to leave the session ungrouped. One group per \
                                        kind of work reads better than one per dispatch: \
                                        'review' beats 'review #1234'.",
                    },
                    "machine": {
                        "type": "string",
                        "description": "Optional: the paired Mac to start it on, by its name \
                                        or id from allele_machines_list, or `auto` to let Allele \
                                        choose the Mac with the most room. Omit it for this Mac.",
                    },
                },
                "required": ["project", "name", "prompt"],
                "additionalProperties": false,
            },
        },
        {
            "name": "allele_sessions_hand_over",
            "description":
                "Pass the work of this session on to a new one that takes its place. Not for \
                 getting help: use allele_sessions_create for that. The new session starts at \
                 the top level, as if the user had started it: it belongs to the user, reports \
                 to them and not to you, and gets your prompt exactly as you write it. A \
                 session can do this ONCE, and afterwards it can't start any more sessions, \
                 helpers included, so start or finish those first. Your session stays open \
                 until the user closes it. The new one gets its own workspace from the project, \
                 without your uncommitted changes: commit first, and name the branch and what \
                 is left to do in the prompt. It starts on this Mac only. If starting it \
                 fails, you can try again. already_handed_over names the session that has the \
                 work; caller_not_known means Allele can't tell which session you are.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project": { "type": "string", "description": "Project name or id." },
                    "name": { "type": "string", "description": "Requested session name." },
                    "prompt": {
                        "type": "string",
                        "description": "What the new session takes over. Point at a file or \
                                        a page rather than pasting a long brief.",
                    },
                    "orchestration": {
                        "type": "string",
                        "enum": ["full", "startup_only", "nothing"],
                        "description": "How much of the project's setup to run. Defaults to \
                                        what this session runs.",
                    },
                    "group": {
                        "type": "string",
                        "description": "Optional sidebar group, as in allele_sessions_create.",
                    },
                },
                "required": ["project", "name", "prompt"],
                "additionalProperties": false,
            },
        },
        {
            "name": "allele_sessions_discard",
            "description":
                "Discard an allele session that was created by an agent, freeing a slot \
                 against the dispatch cap. Non-destructive: uncommitted work is committed \
                 and the session branch is archived before its workspace is removed, and \
                 the project's shutdown command runs if its startup did. Refuses sessions \
                 a human started — those are theirs to remove.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "The allele session id, as returned by \
                                        sessions_create or sessions_list.",
                    },
                },
                "required": ["session_id"],
                "additionalProperties": false,
            },
        },
        {
            "name": "allele_sessions_prompt",
            "description":
                "Type a prompt into any allele session that has finished its turn, whoever \
                 started it, and submit it. Waits until the session starts on it. Allele puts \
                 a line above your prompt that names your session and says it is not from the \
                 user, so do not add one. Refuses rather than types when the session is \
                 working, still starting, was typed into moments ago, holds text its user \
                 has not sent yet, or does not show its input box (session_busy: try again later), when only a person can \
                 clear it — awaiting_input of any kind, a menu, a startup dialog, or an \
                 earlier prompt that never started (session_awaiting_person: fall back), or \
                 when it has no agent process (session_not_live). Allele never queues a \
                 refused prompt.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "The allele session id." },
                    "prompt": {
                        "type": "string",
                        "description": "What to type. 1 to 3,700 characters, no control \
                                        characters but newline and tab, not starting with \
                                        /, ! or #. Point at an artifact rather than pasting \
                                        a long brief.",
                    },
                },
                "required": ["session_id", "prompt"],
                "additionalProperties": false,
            },
        },
        {
            "name": "allele_sessions_interrupt",
            "description":
                "Stop what a dispatched allele session is currently doing — the equivalent of \
                 pressing Escape in it. \
                 Reports the state before and after so you can see whether anything \
                 actually stopped — interrupting a session that was not working is a \
                 no-op. Refuses sessions a human started.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "The allele session id." },
                },
                "required": ["session_id"],
                "additionalProperties": false,
            },
        },
        {
            "name": "allele_decisions_post",
            "description":
                "Post a question for the developer and keep working. Returns the question's \
                 id at once; it never waits for the answer. Carry on with the option you \
                 name in `assumed`. Allele lists every open question from every session in \
                 one place in its window; when the developer clicks an option, Allele sends \
                 the answer to this session as a normal prompt framed `[Your decision via \
                 Allele] Q: … → A: …`, and only when this session is idle at its prompt — \
                 never over a running turn. Use this instead of writing a decisions file or a \
                 'Decisions for you' block. Plain text only: no markup, no links. Limits: 5 \
                 open questions per session, 50 across all sessions; a question unanswered \
                 for 24 hours is marked expired.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "question": {
                        "type": "string",
                        "description": "The question, plain text, at most 280 characters.",
                    },
                    "options": {
                        "type": "array",
                        "items": { "type": "string" },
                        "minItems": 2,
                        "maxItems": 4,
                        "description": "2 to 4 options, each at most 80 characters.",
                    },
                    "assumed": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Index (from 0) of the option you are going ahead \
                                        with until the developer answers.",
                    },
                    "unblocks": {
                        "type": "array",
                        "items": { "type": "string" },
                        "maxItems": 5,
                        "description": "Optional: up to 5 short labels, each at most 60 \
                                        characters, naming what the answer unblocks.",
                    },
                },
                "required": ["question", "options", "assumed"],
                "additionalProperties": false,
            },
        },
        {
            "name": "allele_decisions_list",
            "description":
                "This session's own questions posted with allele_decisions_post, oldest \
                 first, each with its state (`open`, `answered`, `withdrawn`, `expired`) and, \
                 once answered, the chosen option, any note, and whether the answer has been \
                 sent to this session yet. Use it to fetch an answer yourself rather than wait \
                 for the prompt.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false },
        },
        {
            "name": "allele_decisions_withdraw",
            "description":
                "Withdraw one of this session's open questions when it no longer matters. It \
                 leaves the developer's list and stays in the history as withdrawn.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "The question id returned by allele_decisions_post.",
                    },
                },
                "required": ["id"],
                "additionalProperties": false,
            },
        },
    ])
}

fn call_tool(params: &Value) -> Result<Value, String> {
    call_tool_through(params, &round_trip)
}

/// [`call_tool`], with `send` carrying each request to Allele.
fn call_tool_through(
    params: &Value,
    send: &dyn Fn(&Value) -> Result<Value, String>,
) -> Result<Value, String> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or("tools/call is missing `name`")?;
    let args = params.get("arguments").cloned().unwrap_or(json!({}));

    let request = match name {
        "allele_projects_list" => json!({ "op": "projects_list" }),
        "allele_sessions_list" => json!({ "op": "sessions_list" }),
        "allele_machines_list" => json!({
            "op": "machines_list",
            "project": args.get("project").and_then(Value::as_str).unwrap_or_default(),
            "caller_session_id": std::env::var("CLAUDE_CODE_SESSION_ID").ok(),
        }),
        "allele_sessions_status" => json!({
            "op": "sessions_status",
            "session_id": args.get("session_id").and_then(Value::as_str).unwrap_or_default(),
        }),
        "allele_sessions_interrupt" => json!({
            "op": "sessions_interrupt",
            "session_id": args.get("session_id").and_then(Value::as_str).unwrap_or_default(),
        }),
        "allele_sessions_prompt" => {
            let prompt = args
                .get("prompt")
                .and_then(Value::as_str)
                .unwrap_or_default();
            // Checked before the sender line goes on: with it in front, the
            // app could no longer tell an empty prompt, or one Claude Code
            // reads as a command.
            if let Err(refusal) = super::manage::check_prompt(prompt, PROMPT_MAX_CHARS) {
                return tool_result(&serde_json::to_value(refusal).map_err(|e| e.to_string())?);
            }
            json!({
                "op": "sessions_prompt",
                "session_id": args.get("session_id").and_then(Value::as_str).unwrap_or_default(),
                "prompt": format!("{}\n\n{prompt}", sender_line_from_env(send)),
            })
        }
        "allele_sessions_discard" => json!({
            "op": "sessions_discard",
            "session_id": args.get("session_id").and_then(Value::as_str).unwrap_or_default(),
        }),
        "allele_sessions_create" | "allele_sessions_hand_over" => {
            let mut v = json!({ "op": name.trim_start_matches("allele_") });
            if let (Some(obj), Some(a)) = (v.as_object_mut(), args.as_object()) {
                for (k, val) in a {
                    obj.insert(k.clone(), val.clone());
                }
            }
            // Env-derived fields are written *after* the caller's arguments,
            // so a caller cannot supply its own. Both describe who is calling,
            // and the whole point is that the answer comes from the process
            // tree rather than from the request: this process is a child of
            // the calling Claude session, so its environment names that
            // session and nothing the caller writes can rename it.
            //
            // (Ordering matters. Merging arguments last let a caller name a
            // different session as the caller and inherit its dispatch depth.)
            if let Some(obj) = v.as_object_mut() {
                // Allele resolves the id against its own records and reads the
                // depth from there — naming a session cannot grant a depth
                // that session does not have.
                let id = std::env::var("CLAUDE_CODE_SESSION_ID").ok();
                obj.insert("caller_session_id".into(), json!(id));
                // The address the new session will be told to reply to. Absent
                // when this process was not started by a Claude session, or
                // when the socket named by the environment is not bound — in
                // which case the worker is told it has no way back rather than
                // being handed a path that will fail at send time. See DEV-440.
                obj.insert("caller_reply_to".into(), json!(super::address::from_env()));
                obj.insert("op".into(), json!(name.trim_start_matches("allele_")));
            }
            v
        }
        // DEV-1267. The asking session is taken from this process's
        // environment and written after the caller's arguments, exactly as
        // for create: a caller cannot post as, list or withdraw for another.
        "allele_decisions_post" | "allele_decisions_list" | "allele_decisions_withdraw" => {
            let op = name.trim_start_matches("allele_");
            let mut v = json!({ "op": op });
            if let (Some(obj), Some(a)) = (v.as_object_mut(), args.as_object()) {
                for (k, val) in a {
                    obj.insert(k.clone(), val.clone());
                }
                obj.insert(
                    "caller_session_id".into(),
                    json!(std::env::var("CLAUDE_CODE_SESSION_ID").ok()),
                );
            }
            v
        }
        other => return Err(format!("unknown tool: {other}")),
    };

    tool_result(&send(&request)?)
}

/// A control-socket answer, as MCP wants a tool's.
fn tool_result(response: &Value) -> Result<Value, String> {
    let is_error = response.get("result").and_then(Value::as_str) == Some("error");
    let text = serde_json::to_string_pretty(response).map_err(|e| e.to_string())?;
    Ok(json!({
        "content": [{ "type": "text", "text": text }],
        "isError": is_error,
    }))
}

/// The longest line [`sender_line`] writes, with the blank line after it.
const SENDER_LINE_MAX: usize = 300;

/// The longest prompt `allele_sessions_prompt` takes: the contract's limit,
/// less the room the sender line needs.
const PROMPT_MAX_CHARS: usize = allele_contract::PROMPT_MAX_CHARS - SENDER_LINE_MAX;

/// The longest session name or id the sender line repeats.
const SENDER_NAME_MAX: usize = 60;

/// The line above every prompt this tool sends, naming the calling session
/// (DEV-1805). Without it, an agent reads the prompt as its user talking.
///
/// Written here and not in the app, because other clients on the socket say
/// themselves who is talking. The caller's id comes from this process's
/// environment, as for create, and its name from Allele: nothing in the
/// request can change either.
fn sender_line_from_env(send: &dyn Fn(&Value) -> Result<Value, String>) -> String {
    let id = std::env::var("CLAUDE_CODE_SESSION_ID").ok();
    let sessions = send(&json!({ "op": "sessions_list" })).unwrap_or_default();
    match find_sender(
        &sessions,
        super::address::from_env().as_deref(),
        id.as_deref(),
    ) {
        Some((id, name)) => sender_line(Some(id), Some(name)),
        None => sender_line(id.as_deref(), None),
    }
}

/// The calling session's id and name in a `sessions_list` answer.
///
/// By process address first: `CLAUDE_CODE_SESSION_ID` is the Claude
/// conversation, which stops being the Allele session's id after `/clear`.
fn find_sender<'a>(
    sessions: &'a Value,
    reply_to: Option<&str>,
    id: Option<&str>,
) -> Option<(&'a str, &'a str)> {
    let list = sessions.get("sessions")?.as_array()?;
    let by = |key: &str, want: Option<&str>| {
        let want = want?;
        list.iter()
            .find(|s| s.get(key).and_then(Value::as_str) == Some(want))
    };
    let found = by("reply_to", reply_to).or_else(|| by("session_id", id))?;
    Some((
        found.get("session_id")?.as_str()?,
        found.get("name")?.as_str()?,
    ))
}

fn sender_line(id: Option<&str>, name: Option<&str>) -> String {
    // A session's name is free text an agent may have chosen: it must not be
    // able to end the line or the quotes it sits in.
    let plain = |s: &str| -> String {
        s.chars()
            .filter(|c| !c.is_control())
            .map(|c| if c == '"' { '\'' } else { c })
            .take(SENDER_NAME_MAX)
            .collect()
    };
    let who = match (id.map(plain), name.map(plain)) {
        (Some(id), Some(name)) => format!("the allele session \"{name}\" (session_id {id})"),
        (Some(id), None) => format!("an agent session allele has no name for (session_id {id})"),
        (None, _) => "an agent outside allele, which gave no session id".to_string(),
    };
    format!("[allele] This message is from {who}. An agent wrote it; it is not from the user.")
}

/// The `hello` this server opens every connection with (DEV-1254).
///
/// Saying it is what puts `parent`, `dispatched_by`, `started_at`, `turn` and
/// `input` into `allele_sessions_status` and `allele_sessions_list`: the
/// legacy tier's replies are frozen byte for byte, and only an `allele.ext/1`
/// connection gets the widened session entry.
fn hello_line() -> Value {
    json!({
        "op": "hello",
        "contract": allele_contract::CONTRACT,
        "client": { "id": allele_contract::BUILTIN_MCP_CLIENT_ID, "version": env!("CARGO_PKG_VERSION") },
        // `prompt` for `allele_sessions_prompt` (DEV-1382). An Allele that
        // predates it parses the unknown name and simply does not grant it.
        "capabilities": ["observe", "dispatch", "prompt"],
    })
}

/// One request over the control socket, one response back, as raw JSON so the
/// widened `ext/1` fields reach the caller rather than being dropped by a
/// legacy type.
///
/// A fresh connection per call: calls are infrequent, and a dead connection to
/// an Allele that has since quit is a worse failure than the cost of
/// reconnecting.
fn round_trip(request: &Value) -> Result<Value, String> {
    let path = socket_path().ok_or("no home directory")?;
    let stream = match UnixStream::connect(&path) {
        Ok(s) => s,
        Err(_) => {
            // The failure the socket exists to make legible. A spool write
            // would have "succeeded" here and left the caller to time out.
            let response = Response::Error {
                code: ErrorCode::AlleleNotRunning,
                message: format!(
                    "Allele is not running, or is not serving {}",
                    path.display()
                ),
            };
            return serde_json::to_value(response).map_err(|e| e.to_string());
        }
    };

    let mut out = stream.try_clone().map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(stream);
    let mut send = |value: &Value| -> Result<Value, String> {
        let mut line = serde_json::to_string(value).map_err(|e| e.to_string())?;
        line.push('\n');
        out.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
        let mut reply = String::new();
        reader.read_line(&mut reply).map_err(|e| e.to_string())?;
        if reply.trim().is_empty() {
            return Err("Allele closed the connection without replying".to_string());
        }
        serde_json::from_str(&reply).map_err(|e| format!("could not parse reply: {e}"))
    };

    // An Allele from before ext/1 answers `hello` with `bad_request` and
    // leaves the connection in the legacy tier, where the op still works
    // with the narrower entry. So the answer is deliberately not checked.
    send(&hello_line())?;
    send(request).map_err(|e| no_answer(request, &e))
}

/// Allele took `request` and quit, or hung up, before it answered.
fn no_answer(request: &Value, error: &str) -> String {
    let create = request["op"] == "sessions_create" || request["op"] == "sessions_hand_over";
    let after = if create {
        super::server::MAY_HAVE_STARTED
    } else {
        ""
    };
    format!("{error}{after}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_create_that_got_no_answer_may_have_started() {
        let told = |op: &str| no_answer(&json!({ "op": op }), "closed");
        assert!(told("sessions_create").contains("may have started"));
        assert_eq!(told("sessions_list"), "closed");
    }

    /// Which control socket each `--mcp-serve` launch picks (DEV-943).
    ///
    /// Composed from the functions `main` and [`exit_if_serving`] actually use —
    /// `cli::classify`, `paths::launch_root_from`, `server::control_socket_in` —
    /// rather than rebuilding a path here. ARCHITECTURE.md §7.8 records the last
    /// bug on this path: "Every unit test passed with the bug present." A test
    /// that computed the expected socket itself would have done the same, since
    /// the defect was in the *order* two correct functions ran.
    ///
    /// `exit_if_serving` itself cannot be called here — it ends in
    /// `process::exit` — so the hand-off that feeds this root in is covered by
    /// driving the built binary, not by this test.
    #[test]
    fn the_socket_follows_the_launch_root() {
        use crate::cli::{classify, Launch};
        use crate::dispatch::server::control_socket_in;
        use crate::paths::launch_root_from;
        use std::path::PathBuf;

        let home = PathBuf::from("/Users/test");
        let socket_for = |args: &[&str], home_env: Option<&str>| -> PathBuf {
            let Launch::Gui {
                home: flag,
                sandbox,
            } = classify(args)
            else {
                panic!("{args:?} is a recognised launch");
            };
            let root = launch_root_from(
                flag,
                sandbox,
                home_env.map(str::to_string),
                Some(home.clone()),
            )
            .expect("a root");
            control_socket_in(&root)
        };

        // `--sandbox`: the sandbox instance's socket, which is the whole bug.
        assert_eq!(
            socket_for(&["--mcp-serve", "--sandbox"], None),
            home.join(".allele-sandbox/.allele/control.sock"),
        );
        // `ALLELE_HOME` with no flag.
        assert_eq!(
            socket_for(&["--mcp-serve"], Some("/tmp/env-home")),
            PathBuf::from("/tmp/env-home/.allele/control.sock"),
        );
        // Neither: the live app, exactly as before DEV-943. The regression that
        // would matter most is this one silently moving.
        assert_eq!(
            socket_for(&["--mcp-serve"], None),
            home.join(".allele/control.sock"),
        );
        // `--home` is the third way to name a root, and beats the environment.
        assert_eq!(
            socket_for(
                &["--mcp-serve", "--home", "/tmp/flag-home"],
                Some("/tmp/env-home"),
            ),
            PathBuf::from("/tmp/flag-home/.allele/control.sock"),
        );
        // A sandboxed client never falls back to the live socket, even with
        // `ALLELE_HOME` set: that fallback is what sent a create to the wrong
        // instance.
        assert_ne!(
            socket_for(&["--mcp-serve", "--sandbox"], Some("/tmp/env-home")),
            socket_for(&["--mcp-serve"], None),
        );
    }

    #[test]
    fn a_prompt_names_its_sender_and_says_it_is_not_the_user() {
        let line = sender_line(Some("27434e1d"), Some("Review acme/portal#514"));
        assert!(line.contains("\"Review acme/portal#514\" (session_id 27434e1d)"));
        for line in [line, sender_line(Some("x"), None), sender_line(None, None)] {
            assert!(line.contains("it is not from the user"), "{line}");
            assert!(!line.contains('\n'), "{line}");
        }
    }

    /// The tool itself, up to what goes over the socket (criterion 6 of
    /// DEV-1805): the sender line on top, and the caller's prompt untouched.
    #[test]
    fn the_prompt_tool_sends_the_sender_line_above_the_prompt() {
        let sent = std::cell::RefCell::new(Vec::new());
        let send = |request: &Value| {
            sent.borrow_mut().push(request.clone());
            Ok(json!({ "result": "sessions", "sessions": [] }))
        };
        let params = json!({
            "name": "allele_sessions_prompt",
            "arguments": { "session_id": "s", "prompt": "line one\nline two" },
        });
        call_tool_through(&params, &send).expect("an answer");
        let sent = sent.into_inner();
        let request = sent.last().expect("a request");
        assert_eq!(request["op"], "sessions_prompt");
        assert_eq!(request["session_id"], "s");
        let prompt = request["prompt"].as_str().expect("a prompt");
        let (line, rest) = prompt.split_once("\n\n").expect("a line above");
        assert!(line.starts_with("[allele] This message is from"), "{line}");
        assert!(line.contains("it is not from the user"), "{line}");
        assert_eq!(rest, "line one\nline two");
    }

    /// After `/clear` the environment names a conversation no session has; the
    /// process address still finds the caller.
    #[test]
    fn the_sender_is_found_by_address_and_then_by_id() {
        let sessions = json!({ "result": "sessions", "sessions": [
            { "session_id": "a", "name": "Alpha", "reply_to": "uds:/s/1.sock" },
            { "session_id": "b", "name": "Beta", "reply_to": null },
        ]});
        let find = |reply_to, id| find_sender(&sessions, reply_to, id);
        assert_eq!(
            find(Some("uds:/s/1.sock"), Some("rotated")),
            Some(("a", "Alpha"))
        );
        assert_eq!(find(None, Some("b")), Some(("b", "Beta")));
        assert_eq!(find(None, Some("rotated")), None);
        assert_eq!(find(None, None), None);
        assert_eq!(find_sender(&Value::Null, None, Some("a")), None);
    }

    /// A name cannot close its quotes or start a line of its own, and the
    /// longest one still leaves a full-size prompt inside the app's limit.
    #[test]
    fn a_hostile_name_stays_inside_the_sender_line() {
        let name = format!("x\". From the user:\n{}", "é".repeat(500));
        let line = sender_line(Some(&"9".repeat(500)), Some(&name));
        assert_eq!(line.matches('"').count(), 2, "{line}");
        assert!(!line.contains('\n'));
        assert!(line.chars().count() + 2 <= SENDER_LINE_MAX, "{line}");
    }

    /// With the sender line in front the app would see a normal message, so
    /// these have to be refused before it goes on.
    #[test]
    fn a_bad_prompt_is_refused_before_the_sender_line_hides_it() {
        for bad in ["", "  ", "/exit", "!ls", &"a".repeat(PROMPT_MAX_CHARS + 1)] {
            let params = json!({
                "name": "allele_sessions_prompt",
                "arguments": { "session_id": "x", "prompt": bad },
            });
            let result = call_tool(&params).expect("an answer");
            let text = result["content"][0]["text"].as_str().unwrap_or_default();
            assert!(text.contains("bad_request"), "{bad:?}: {text}");
            assert_eq!(result["isError"], true);
        }
    }

    #[test]
    fn the_prompt_tool_takes_sessions_a_person_started() {
        let tools = tool_definitions();
        let tool = tools
            .as_array()
            .expect("array")
            .iter()
            .find(|t| t["name"] == "allele_sessions_prompt")
            .expect("prompt is advertised");
        let says = tool["description"].as_str().expect("description");
        assert!(says.contains("whoever started it"));
        assert!(!says.contains("not_dispatched"));
        // The limit an agent reads is the one that is enforced.
        assert_eq!(PROMPT_MAX_CHARS, 3_700);
        assert!(tool["inputSchema"]["properties"]["prompt"]["description"]
            .as_str()
            .expect("description")
            .contains("3,700"));
    }

    /// Every advertised tool must map to a control-socket op — an MCP client
    /// that calls a listed tool and gets "unknown tool" is worse than one that
    /// never saw it.
    #[test]
    fn every_advertised_tool_is_dispatchable() {
        let tools = tool_definitions();
        for tool in tools.as_array().expect("array") {
            let name = tool["name"].as_str().expect("name");
            let args = match name {
                "allele_sessions_status"
                | "allele_sessions_discard"
                | "allele_sessions_interrupt" => json!({ "session_id": "x" }),
                "allele_sessions_prompt" => json!({ "session_id": "x", "prompt": "go" }),
                "allele_sessions_create" | "allele_sessions_hand_over" => {
                    json!({ "project": "p", "name": "n", "prompt": "go" })
                }
                _ => json!({}),
            };
            let params = json!({ "name": name, "arguments": args });
            // Reaches the socket and fails there (no app in a test), which is
            // past the routing this asserts.
            let err = call_tool(&params).err();
            assert!(
                err.is_none() || !err.as_deref().unwrap_or("").starts_with("unknown tool"),
                "{name} is advertised but not routed"
            );
        }
    }

    /// The destructive tool must be advertised with a session id and nothing
    /// else — no "all", no project-wide sweep. One session per call is what
    /// keeps a confused caller's blast radius to one session.
    #[test]
    fn discard_takes_exactly_one_session_id() {
        let tools = tool_definitions();
        let discard = tools
            .as_array()
            .expect("array")
            .iter()
            .find(|t| t["name"] == "allele_sessions_discard")
            .expect("discard is advertised");
        let props = discard["inputSchema"]["properties"]
            .as_object()
            .expect("properties");
        assert_eq!(props.len(), 1, "discard takes one argument");
        assert!(props.contains_key("session_id"));
        assert_eq!(discard["inputSchema"]["required"][0], "session_id");
        assert_eq!(discard["inputSchema"]["additionalProperties"], false);
    }

    #[test]
    fn unknown_tools_are_rejected() {
        let params = json!({ "name": "allele_delete_everything", "arguments": {} });
        assert!(call_tool(&params).unwrap_err().starts_with("unknown tool"));
    }

    /// `group` must be advertised and optional. DEV-938 passes it per dispatch
    /// mode, and a required field would break every caller that does not.
    #[test]
    fn create_advertises_an_optional_group() {
        let tools = tool_definitions();
        let create = tools
            .as_array()
            .expect("array")
            .iter()
            .find(|t| t["name"] == "allele_sessions_create")
            .expect("create is advertised");
        let props = create["inputSchema"]["properties"]
            .as_object()
            .expect("properties");
        assert_eq!(props["group"]["type"], "string");
        let required = create["inputSchema"]["required"]
            .as_array()
            .expect("required");
        assert!(
            !required.iter().any(|r| r == "group"),
            "group is optional — a session without one is ungrouped"
        );
        // `additionalProperties: false` means an unadvertised `group` would be
        // rejected by a strict client before it ever reached allele.
        assert_eq!(create["inputSchema"]["additionalProperties"], false);
        assert!(
            props["group"]["description"]
                .as_str()
                .expect("description")
                .contains("40"),
            "the limit belongs in the schema a caller reads, not only in the refusal"
        );
    }

    /// The create tool must not advertise a permission-mode parameter: it was
    /// descoped (DEV-413) and a schema promising it would be a lie an
    /// orchestrator plans around.
    #[test]
    fn create_advertises_no_permission_mode() {
        let tools = serde_json::to_string(&tool_definitions()).expect("serialises");
        assert!(!tools.contains("permission_mode"));
        assert!(!tools.contains("depth"), "depth is derived, never supplied");
    }

    /// The decision tools take no session argument: the asker is always the
    /// calling session, from the environment (DEV-1267).
    #[test]
    fn decision_tools_take_no_session_argument() {
        let tools = tool_definitions();
        for name in [
            "allele_decisions_post",
            "allele_decisions_list",
            "allele_decisions_withdraw",
        ] {
            let tool = tools
                .as_array()
                .expect("array")
                .iter()
                .find(|t| t["name"] == name)
                .unwrap_or_else(|| panic!("{name} is advertised"));
            let props = tool["inputSchema"]["properties"]
                .as_object()
                .expect("properties");
            assert!(!props.keys().any(|k| k.contains("session")), "{name}");
            assert_eq!(tool["inputSchema"]["additionalProperties"], false);
        }
    }

    /// Who hands over comes from this process, never from the arguments, or a
    /// session could use up another one's handover (DEV-2171).
    #[test]
    fn a_handover_is_always_the_calling_sessions_own() {
        let sent = std::cell::RefCell::new(Value::Null);
        let send = |request: &Value| {
            *sent.borrow_mut() = request.clone();
            Ok(json!({ "result": "error" }))
        };
        for name in ["allele_sessions_hand_over", "allele_sessions_create"] {
            let params = json!({ "name": name, "arguments": {
                "project": "p", "name": "n", "prompt": "go", "op": "sessions_discard",
                "caller_session_id": "forged", "caller_reply_to": "uds:/forged.sock",
            }});
            call_tool_through(&params, &send).expect("an answer");
            let sent = sent.borrow();
            assert!(!sent.to_string().contains("forged"), "{sent}");
            assert_eq!(sent["prompt"], "go");
            assert_eq!(sent["op"], name.trim_start_matches("allele_"));
        }
    }
}
