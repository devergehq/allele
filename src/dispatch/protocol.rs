//! Wire types for the allele control socket (DEV-415).
//!
//! One request per line, one response per line, both newline-delimited JSON
//! over a Unix socket. Line framing rather than a length prefix because every
//! payload here is small and human-readable, and a wire a person can `nc` at
//! is worth more during development than a few saved bytes.
//!
//! These types are deliberately **separate from allele's internal types**.
//! `SessionState` mirrors [`crate::session::SessionStatus`] today, but the
//! internal enum is free to gain variants or be refactored, and an MCP client
//! on the other side of this socket is not free to keep up. The conversion is
//! one function, and it is the only place the two vocabularies meet.

// Consumers land with the socket listener in the next commit; these types are
// the contract they are written against.
#![allow(dead_code)]

use serde::{Deserialize, Serialize};

use crate::session::{Orchestration, SessionStatus};

// ── Requests ────────────────────────────────────────────────────────────

/// Who on a paired Mac made a request (DEV-1194). That Mac's Allele says so, in
/// the frame around the request. `None` wherever this is optional: the request
/// came over `control.sock`, or from an Allele that doesn't say yet.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AskedBy {
    /// Someone clicked in that Mac's window. They count as this Mac's user.
    Person,
    /// An agent in one of that Mac's sessions.
    Agent,
}

/// A call from an MCP client.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// Registered projects a session can be created in.
    ProjectsList,
    /// Add a project to this Mac (DEV-2030). Only a paired Mac may ask, over
    /// its control stream, where the rights are checked and
    /// [`crate::project_adds`] answers. Refused on `control.sock`: adding a
    /// project is for a person, not for an agent.
    ProjectsAdd(crate::project_adds::AddProject),
    /// Run a project's ready check on this Mac (DEV-2031), named by its id.
    /// Only a paired Mac may ask, as for `ProjectsAdd`: it runs the project's
    /// own command outside any session. [`crate::ready`] answers.
    ProjectsCheck { project: String },
    /// Could this Mac take a session for `project`, and how busy is it
    /// (DEV-1778)? Starts and reserves nothing. [`crate::runner`] answers.
    RunnerOffer {
        project: crate::sync::meta::ProjectIdentity,
    },
    /// This Mac and each paired one: would it take a session for `project`,
    /// and how busy is it (DEV-2199)? Refused from a paired Mac.
    MachinesList {
        project: String,
        #[serde(default)]
        caller_session_id: Option<String>,
    },
    /// Every session this allele knows about, dispatched or not.
    SessionsList,
    /// One session, by its stable allele id.
    SessionsStatus { session_id: String },
    /// Provision a workspace and start a session in it.
    SessionsCreate(CreateRequest),
    /// Pass the calling session's work on to a new session at the top level
    /// (DEV-2171). [`super::handover`] answers, with `Created`.
    SessionsHandOver(HandOverRequest),
    /// Remove a dispatched session, archiving its work.
    SessionsDiscard { session_id: String },
    /// Stop a session's agent and keep its session folder (DEV-2205). Only a
    /// person may ask, from a paired Mac's window: refused on `control.sock`.
    SessionsSuspend { session_id: String },
    /// Start a suspended session again (DEV-2205). As for `SessionsSuspend`.
    SessionsResume { session_id: String },
    /// Stop whatever a dispatched session is currently doing.
    SessionsInterrupt { session_id: String },
    /// Type a prompt into a session that is between turns, and
    /// submit it (DEV-1382). See `allele_contract::SessionsPrompt` for when it
    /// refuses.
    SessionsPrompt { session_id: String, prompt: String },
    /// Post a question for the developer; returns at once (DEV-1267).
    DecisionsPost(crate::decisions::PostRequest),
    /// The calling session's own questions, with any answers (DEV-1267).
    DecisionsList {
        #[serde(default)]
        caller_session_id: Option<String>,
    },
    /// Withdraw one of the calling session's open questions (DEV-1267).
    DecisionsWithdraw {
        id: String,
        #[serde(default)]
        caller_session_id: Option<String>,
    },
}

/// Parameters for `sessions.create`.
///
/// Deliberately four fields. Everything an orchestrator wants to say to the
/// session it is starting belongs in `prompt`; a parameter added here is one
/// allele has to maintain and version forever. Notably absent:
///
/// - **`permission_mode`** — descoped, see DEV-413. Dispatched sessions
///   inherit `permissions.defaultMode` from the operator's `settings.json`.
/// - **`depth`** — derived by allele from the creating session, never
///   supplied. Anything a dispatched session can assert about its own depth
///   is something it can be wrong about, and the sessions doing the asserting
///   are the ones running the rule that causes the recursion.
/// - **any settings or allowlist override** — see DEV-413's note on why a
///   scalar permission comparison is only sound while the allowlist is held
///   constant across creator and child.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CreateRequest {
    /// Project name or id, as returned by `projects.list`.
    pub project: String,
    /// Requested session name. Allele may return a *different* name — see
    /// [`CreatedSession::name`].
    pub name: String,
    /// Sent to the agent once the session is up. Keep it short and point at
    /// an artifact: one atomic paste has nothing to interleave, and the
    /// failure mode of a truncated brief is a session starting confidently
    /// on half a specification.
    pub prompt: String,
    /// How much of the project's setup to run. Defaults to `Nothing` for
    /// dispatched sessions — a worker clones a workspace, does one job and is
    /// discarded, and most of them never touch the project's services: they
    /// run the test binary directly, or against SQLite. Provisioning a
    /// database, a server, a queue worker and a bundler for that is overhead
    /// paid on every dispatch to be used by few.
    ///
    /// A dispatcher whose work genuinely needs them asks for `StartupOnly`
    /// (or `Full`) explicitly, so the cost lands on the dispatch that wanted
    /// it rather than on all of them.
    #[serde(default = "default_dispatch_orchestration")]
    pub orchestration: Orchestration,
    /// The calling session's Claude session id, taken from
    /// `CLAUDE_CODE_SESSION_ID` in the MCP server's own environment.
    ///
    /// An identity **claim**, resolved by allele against its own records. The
    /// depth it implies is read from allele's record of that session, never
    /// from the caller — so naming a session cannot grant a depth that
    /// session does not have.
    ///
    /// The claim itself is unverified: a caller can omit or alter it, and an
    /// unknown id is treated as depth 0. That bounds the *accident* case —
    /// a session recursing because its own rules told it to — and nothing
    /// more. It is not a security control; see DEV-419 for the enforceable
    /// half, which cannot live here because allele cannot see processes it
    /// did not spawn.
    #[serde(default)]
    pub caller_session_id: Option<String>,
    /// The calling session's messaging address, taken from
    /// `CLAUDE_CODE_MESSAGING_SOCKET` in the MCP server's own environment and
    /// prefixed `uds:` (DEV-440).
    ///
    /// Prepended to the dispatched session's prompt so it can reply without
    /// the dispatcher having to state an address — which it cannot do
    /// correctly, because `ListAgents` does not list self and the name in its
    /// sidebar is not the name its process answers to.
    ///
    /// Absent means "the caller has no reachable address". That is reported to
    /// the worker explicitly rather than dropped; see
    /// [`crate::dispatch::address::dispatch_preamble`].
    #[serde(default)]
    pub caller_reply_to: Option<String>,
    /// Sidebar group to place the new session in (DEV-853).
    ///
    /// Free text, trimmed; at most 40 characters, refused with
    /// [`ErrorCode::BadRequest`] above that. `None` — or absent, or empty —
    /// leaves the session ungrouped, which is where every session sat before
    /// groups existed.
    ///
    /// **Matched ignoring case against the project's existing groups**, and the
    /// first spelling that project saw is the one stored and displayed: a
    /// dispatcher passing `Review` into a project that already has `review`
    /// joins it rather than creating a second group. Scoped to one project, so
    /// the same name in two projects is two groups.
    ///
    /// This is the half of the contract DEV-938 (Locus) is written against —
    /// one group per dispatch mode, so a dispatcher's reviewers sit together
    /// instead of scattered through 56 sessions.
    #[serde(default)]
    pub group: Option<String>,
    /// The Mac to start on, by the name it is paired under or by its id
    /// (DEV-2199). Absent, or this Mac's own name: here. Read only on the Mac
    /// where the caller is; it never goes on to another.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    /// Who started whom up to the caller, when the caller is on a paired Mac.
    /// Allele there fills it in; from `control.sock` it is ignored.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chain: Vec<crate::session::Ancestor>,
    /// The new session's id, chosen by the paired Mac that asks (DEV-2199). It
    /// writes the id down before it asks, so that it can find the session
    /// whatever the answer is, and also without one. Ignored from anyone else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

/// Parameters for `sessions.hand_over`, which mean what they do in
/// [`CreateRequest`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HandOverRequest {
    pub project: String,
    pub name: String,
    pub prompt: String,
    /// Absent: as much of the project's setup as the calling session runs,
    /// since the new one takes its place.
    #[serde(default)]
    pub orchestration: Option<Orchestration>,
    /// Unlike in a create, a caller that Allele doesn't know is refused.
    #[serde(default)]
    pub caller_session_id: Option<String>,
    /// Only to find the caller by its process. The new session isn't told.
    #[serde(default)]
    pub caller_reply_to: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
    /// Read only to refuse it: a handover stays on this Mac.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
}

/// Dispatched sessions start bare unless they ask for more (DEV-441).
///
/// Deliberately *not* [`Orchestration::default()`], which is `Full`: that is
/// the right answer for a human opening the New Session dialog in a project
/// they are about to work in, and the wrong one for an agent that wants a
/// workspace, a branch, and nothing else running behind it.
fn default_dispatch_orchestration() -> Orchestration {
    Orchestration::Nothing
}

// ── Responses ───────────────────────────────────────────────────────────

/// The reply to a [`Request`]. Exactly one is written per request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Response {
    Projects {
        projects: Vec<ProjectSummary>,
    },
    /// `projects_add`: it is being added, or it was there. What happens to it
    /// follows as `project_add` frames for this repository (DEV-2030).
    ProjectAdding {
        repository: String,
    },
    /// `projects_check`: what it found. Without a result, the project has no
    /// check.
    ProjectChecked {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        readiness: Option<crate::ready::Readiness>,
    },
    /// The answer to `machines_list`, this Mac first.
    Machines {
        machines: Vec<Machine>,
    },
    /// `runner_offer`.
    RunnerOffer {
        offer: Box<crate::runner::Offer>,
    },
    Sessions {
        sessions: Vec<SessionSummary>,
    },
    /// Boxed because [`SessionSummary`] is the largest thing on this wire, and
    /// `dispatch::manage::claim` returns a `Response` as its `Err`. Unboxed, one
    /// 136-byte variant set the size of every `Result<_, Response>` in the
    /// module. Invisible on the wire — serde treats `Box<T>` as `T`.
    Status {
        session: Box<SessionSummary>,
    },
    Created {
        session: Box<CreatedSession>,
    },
    Discarded {
        session: DiscardedSession,
    },
    Interrupted {
        session: InterruptedSession,
    },
    /// `sessions_suspend` (DEV-2205).
    Suspended {
        session: InterruptedSession,
    },
    /// `sessions_resume` (DEV-2205).
    Resumed {
        session: InterruptedSession,
    },
    /// `sessions_prompt` (DEV-1382). The same states-on-both-sides shape as
    /// `interrupted`.
    Prompted {
        session: InterruptedSession,
    },
    Error {
        code: ErrorCode,
        message: String,
    },
    /// `decisions_post` (DEV-1267). Boxed for the reason `Status` is.
    DecisionPosted {
        decision: Box<crate::decisions::DecisionSummary>,
    },
    /// `decisions_list` (DEV-1267).
    Decisions {
        decisions: Vec<crate::decisions::DecisionSummary>,
    },
    /// `decisions_withdraw` (DEV-1267).
    DecisionWithdrawn {
        decision: Box<crate::decisions::DecisionSummary>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProjectSummary {
    pub id: String,
    pub name: String,
    pub source_path: String,
    /// Live sessions in this project, dispatched or not.
    pub session_count: usize,
    /// Which repository this is, as `host/path` with no user name, password or
    /// token (DEV-2028). Absent when the project has no remote that another Mac
    /// could use, and from a Mac on an older version. Match it with
    /// [`crate::sync::identity::resolve`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_remote: Option<String>,
    /// What its last ready check on that Mac found (DEV-2031). Absent before
    /// the first one, without a check, and from a Mac on an older version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readiness: Option<crate::ready::Readiness>,
}

/// What `sessions.create` returns.
///
/// **`name` is not an address.** `SendMessage` resolves names against the
/// Claude Code *process* name, which is fixed at spawn, while this one is
/// allele's mutable label — auto-naming rewrites it seconds after the first
/// prompt lands. Resolving it via `ListAgents` may find nothing, or may find
/// a different session carrying the same string.
///
/// `reply_to` is an address, and is the one to use. See DEV-440.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CreatedSession {
    /// Allele's stable session id — the **only durable identity** here.
    /// Names are stable in practice; refs are not stable at all. Key on this.
    pub session_id: String,
    /// The name allele actually minted, which may differ from the requested
    /// one. Uniqueness is enforced across *every session allele has ever
    /// created*, not just live ones — a dead session is absent from
    /// `ListAgents` and its name is exactly the one that would collide,
    /// silently retargeting a caller holding an amortised bare name.
    pub name: String,
    pub project: String,
    pub state: SessionState,
    /// The new session's own messaging address, as `uds:<path>` (DEV-440).
    ///
    /// Derived from the agent process, so it survives every rename and can
    /// never collide with another session's. Use it to send follow-ups
    /// instead of resolving `name`.
    ///
    /// `None` means allele could not find a bound socket for the process —
    /// reported honestly rather than guessed, because a plausible-looking
    /// wrong address is worse than an absent one.
    pub reply_to: Option<String>,
    /// The paired Mac it was started on (DEV-2199). Absent for this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    /// Work in the caller's own folder that the session on the other Mac can't
    /// have, because it was never pushed: commits, and files not committed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missing_there: Option<String>,
    /// Why Allele chose this Mac, when it was asked to (DEV-2200).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chosen_because: Option<String>,
}

/// One Mac in the answer to `machines_list`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Machine {
    /// What to give as `machine` in a create.
    pub name: String,
    /// The same, for when two are called alike. Absent for this Mac.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub this_mac: bool,
    /// Why it would take no session now. Absent when it would.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,
    /// What it measured, if it answered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offer: Option<Box<crate::runner::Offer>>,
}

/// What `sessions.discard` returns.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DiscardedSession {
    pub session_id: String,
    pub name: String,
    pub project: String,
    /// The state the session was in when it was discarded.
    ///
    /// Reported so a caller that killed something mid-turn can notice.
    /// Discarding a `running` session is allowed — stopping a runaway is a
    /// legitimate reason to reach for this — so the response says what was
    /// stopped rather than the request refusing to stop it.
    pub was_state: SessionState,
}

/// What `sessions.interrupt` returns.
///
/// Reports the state on both sides of the interrupt rather than asserting
/// success, so a caller can see whether anything actually stopped. An
/// interrupt sent to a session that was not running is a no-op, and this
/// makes that visible instead of implying otherwise.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InterruptedSession {
    pub session_id: String,
    pub name: String,
    pub was_state: SessionState,
    pub now_state: SessionState,
}

/// A session's current state.
///
/// **`ListAgents` cannot express this.** It collapses every one of these into
/// idle/busy, which means a session blocked on a permission prompt is
/// indistinguishable there from one that has finished. Callers must key on
/// this field and never conclude a worker is done from `ListAgents`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    /// Actively working.
    Running,
    /// Finished a response turn and is waiting for the next prompt.
    ResponseReady,
    /// **Blocked on a permission prompt. Nobody is coming unless a human
    /// acts.** Sticky by design: allele will not let a later turn-complete
    /// overwrite it, so the signal can be trusted rather than re-checked.
    AwaitingInput,
    /// Started, or ended. After a confirmed `create()` this cannot mean
    /// "never received its prompt" — creation does not report success until
    /// the prompt is observed arriving.
    Idle,
    /// Rehydrated from disk with no agent process attached.
    Suspended,
    Done,
}

impl From<SessionStatus> for SessionState {
    fn from(s: SessionStatus) -> Self {
        match s {
            SessionStatus::Running => SessionState::Running,
            SessionStatus::ResponseReady => SessionState::ResponseReady,
            SessionStatus::AwaitingInput => SessionState::AwaitingInput,
            SessionStatus::Idle => SessionState::Idle,
            SessionStatus::Suspended => SessionState::Suspended,
            SessionStatus::Done => SessionState::Done,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionSummary {
    pub session_id: String,
    pub name: String,
    pub project: String,
    pub state: SessionState,
    /// Seconds since `state` last changed.
    ///
    /// Carried because "blocked for 40 minutes" is actionable and "blocked"
    /// is only a state. A fleet orchestrator watching twenty sessions needs
    /// to tell a permission prompt that just appeared from one that has been
    /// stranded since before lunch.
    pub state_age_secs: u64,
    /// `true` when allele started this session on behalf of another session.
    pub dispatched: bool,
    /// Dispatch depth: 0 for human-started, 1 for dispatched by a human's
    /// session, and so on. Derived by allele; never accepted from a caller.
    pub depth: u8,
    /// This session's messaging address, as `uds:<path>` (DEV-440).
    ///
    /// The durable way to reach it: derived from the agent process rather than
    /// from `name`, so renaming cannot break it and two sessions sharing a
    /// name cannot share it. This is also how a session discovers **its own**
    /// address to hand out — `ListAgents` does not list self, so looking up
    /// its own `session_id` here is the only route.
    ///
    /// `None` for a suspended session, or one whose socket allele cannot find.
    #[serde(default)]
    pub reply_to: Option<String>,
    /// The session's sidebar group, `null` when it has none (DEV-853).
    ///
    /// In the owning project's spelling, which may differ in case from what a
    /// caller passed to `sessions.create` — the project's first spelling wins.
    /// A dispatcher reads this to tell which of its own workers it is looking
    /// at without keeping a map of session ids to the work it sent.
    #[serde(default)]
    pub group: Option<String>,
}

/// Why a request failed.
///
/// The contract is **non-interactive**: allele never raises UI in response to
/// a control-socket call, and always answers with one of these. Two of
/// allele's normal creation paths are interactive — a missing source path
/// opens a Relocate modal, a dirty worktree prompts — and both must become
/// codes here rather than a dialog nobody is watching.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// Reserved for the client side: the socket refused the connection.
    /// Allele itself can never send this — which is the point of using a
    /// socket. A request written to a spool always "succeeds", leaving a
    /// caller unable to tell "busy" from "not running" except by timing out.
    AlleleNotRunning,
    ProjectNotRegistered,
    SourcePathMissing,
    WorktreeDirty,
    CloneFailed,
    BranchResolutionFailed,
    AgentNotConfigured,
    /// The dispatched-session cap is full. Counts dispatched sessions only;
    /// human-started ones are uncapped, because a human can see what they
    /// are doing and an orchestrator in a loop cannot. Also sent while macOS
    /// stands still (DEV-2077): either way, wait and ask again.
    CapacityExceeded,
    /// Dispatch depth limit reached. Bounds *dispatch* recursion only —
    /// a session can still shell out to other tooling that allele cannot see.
    DepthLimitExceeded,
    /// The session started, but allele never saw the prompt arrive.
    ///
    /// The session is **left alive and visible** deliberately. A visible idle
    /// session is recoverable by a human; a phantom success reported to an
    /// orchestrator is not.
    PromptDeliveryUnconfirmed,
    /// `sessions_discard` and `sessions_interrupt`: the session exists but was
    /// started by a human, not by an agent. Prompting one is allowed (DEV-1805).
    /// A person at a paired Mac is not refused either (DEV-1194).
    ///
    /// A caller may clean up what agents created; a human's session is not
    /// the agent's to delete. Distinct from `bad_request` so a caller can
    /// tell "you may not do that" from "that does not exist".
    NotDispatched,
    /// No session with that id, on any op that takes a `session_id` (DEV-1145).
    ///
    /// **Its own code so a caller can tell "that session is gone" from "you
    /// asked wrongly" without reading the message.** Review Desk's status strip
    /// draws a gone session differently from an Allele that refused the
    /// question, and the Locus dispatcher starts a fresh session only on this
    /// answer — before it existed both matched the text `no session with id`,
    /// which is still the message, so a caller doing that keeps working.
    SessionNotFound,
    /// The caller is a paired machine whose grant does not cover this op
    /// (DEV-1161): `view` for the read ops, `control` for create, interrupt
    /// and discard. Never sent on `control.sock`, whose caller is this
    /// machine's own user.
    PermissionDenied,
    /// Malformed request, unknown project field, etc.
    BadRequest,
    Internal,
    /// `sessions_prompt`: the session is working, still starting up, was typed
    /// into moments ago (DEV-1382), holds text its user has not sent, or does
    /// not show its input box (DEV-1805). None of it needs the caller's help to clear, so the caller
    /// retries; Allele keeps no queue of its own, for the reason DEV-430 gave.
    SessionBusy,
    /// `sessions_prompt`: only a person can clear what the session is waiting
    /// on — `awaiting_input` of any kind, a menu, a startup dialog, or an
    /// earlier prompt that never started (DEV-1382). Nothing is typed.
    SessionAwaitingPerson,
    /// `sessions_prompt`: suspended, done, or no agent input editor accepting a
    /// paste (DEV-1382).
    SessionNotLive,
    /// The session is on a paired Mac that didn't answer (DEV-2193). It may well
    /// be there, and may have done what was asked, so this is never
    /// `session_not_found`.
    MachineUnreachable,
    /// A paired Mac listed the session and no longer does (DEV-2193): archived
    /// or moved there, or its window is closed. Its work may still be there.
    SessionNotListed,
    /// `sessions_create`: the named Mac answered that it takes no session now
    /// (DEV-2199). Nothing was started, there or on another Mac.
    MachineRefused,
    /// `sessions_create`: the session started, but its agent's process ended
    /// before it was seen to take its prompt (DEV-2211). The session is there,
    /// as done.
    AgentExited,
    /// `sessions_hand_over` and `sessions_create`: the calling session has
    /// handed its work over, and starts no more sessions (DEV-2171).
    AlreadyHandedOver,
    /// `sessions_hand_over`: Allele can't tell which of its sessions is asking
    /// (DEV-2171).
    CallerNotKnown,
}

/// The answer to any op naming a session Allele has no record of.
///
/// One function for the three places that look a session up — `sessions.status`,
/// `sessions.discard`, and the claim behind `sessions.interrupt` — so they cannot
/// drift apart on the code or the words. The message keeps its old text, which
/// callers matched before the code existed.
pub fn no_such_session(session_id: &str) -> Response {
    Response::Error {
        code: ErrorCode::SessionNotFound,
        message: format!("no session with id {session_id}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip_over_the_wire() {
        let reqs = [
            Request::ProjectsList,
            Request::SessionsList,
            Request::SessionsStatus {
                session_id: "abc".into(),
            },
            Request::SessionsCreate(CreateRequest {
                project: "allele".into(),
                name: "Fix The Thing".into(),
                prompt: "read https://example.test/brief".into(),
                orchestration: Orchestration::StartupOnly,
                caller_session_id: Some("caller".into()),
                caller_reply_to: Some("uds:/tmp/cc-socks/65452.sock".into()),
                group: Some("review".into()),
                machine: None,
                chain: Vec::new(),
                session_id: None,
            }),
        ];
        for r in reqs {
            let line = serde_json::to_string(&r).expect("serialises");
            assert!(
                !line.contains('\n'),
                "line framing forbids embedded newlines"
            );
            assert_eq!(serde_json::from_str::<Request>(&line).expect("parses"), r);
        }
    }

    /// Discard must round-trip like every other op — it is the one that
    /// removes a workspace, so a malformed request reaching the handler is
    /// the worst case in this protocol.
    #[test]
    fn discard_round_trips_over_the_wire() {
        let r = Request::SessionsDiscard {
            session_id: "b1413d28".into(),
        };
        let line = serde_json::to_string(&r).expect("serialises");
        assert_eq!(line, r#"{"op":"sessions_discard","session_id":"b1413d28"}"#);
        assert_eq!(serde_json::from_str::<Request>(&line).expect("parses"), r);
    }

    /// DEV-1382: the spelling Review Desk is written against.
    #[test]
    fn prompt_round_trips_over_the_wire() {
        let r = Request::SessionsPrompt {
            session_id: "s1".into(),
            prompt: "a question is waiting".into(),
        };
        let line = serde_json::to_string(&r).expect("serialises");
        assert_eq!(
            line,
            r#"{"op":"sessions_prompt","session_id":"s1","prompt":"a question is waiting"}"#
        );
        assert_eq!(serde_json::from_str::<Request>(&line).expect("parses"), r);

        let answer = Response::Prompted {
            session: InterruptedSession {
                session_id: "s1".into(),
                name: "Review".into(),
                was_state: SessionState::ResponseReady,
                now_state: SessionState::Running,
            },
        };
        let encoded = serde_json::to_value(&answer).expect("serialises");
        assert_eq!(encoded["result"], "prompted");
        assert_eq!(encoded["session"]["was_state"], "response_ready");
    }

    #[test]
    fn interrupt_round_trips_over_the_wire() {
        let r = Request::SessionsInterrupt {
            session_id: "s1".into(),
        };
        let line = serde_json::to_string(&r).expect("serialises");
        assert_eq!(line, r#"{"op":"sessions_interrupt","session_id":"s1"}"#);
        assert_eq!(serde_json::from_str::<Request>(&line).expect("parses"), r);
    }

    /// `not_dispatched` has to be distinguishable on the wire from
    /// `bad_request`: "you may not do that" and "that does not exist" want
    /// different responses from a caller.
    #[test]
    fn refusing_a_human_session_is_its_own_code() {
        assert_eq!(
            serde_json::to_string(&ErrorCode::NotDispatched).expect("serialises"),
            "\"not_dispatched\""
        );
        assert_ne!(ErrorCode::NotDispatched, ErrorCode::BadRequest);
    }

    /// An unknown session id is its own code, distinct from a malformed
    /// request, and keeps the message callers used to match (DEV-1145).
    #[test]
    fn an_unknown_session_is_its_own_code() {
        let response = no_such_session("nope");
        let line = serde_json::to_string(&response).expect("serialises");
        assert_eq!(
            line,
            r#"{"result":"error","code":"session_not_found","message":"no session with id nope"}"#
        );
        assert_ne!(ErrorCode::SessionNotFound, ErrorCode::BadRequest);
        assert_eq!(
            serde_json::from_str::<Response>(&line).expect("parses"),
            response
        );
    }

    /// A dispatched session that isn't told otherwise starts bare: a
    /// workspace and a branch, and none of the project's setup behind them.
    #[test]
    fn create_defaults_to_nothing() {
        let r: CreateRequest =
            serde_json::from_str(r#"{"project":"p","name":"n","prompt":"go"}"#).expect("parses");
        assert_eq!(r.orchestration, Orchestration::Nothing);
    }

    /// The dispatch default is a separate decision from the type's `Default`,
    /// and they deliberately disagree: `Full` is right for a human opening the
    /// New Session dialog, `Nothing` for an agent that wants a workspace. A
    /// refactor collapsing the two would silently start a project's whole
    /// stack behind every dispatched session.
    #[test]
    fn dispatch_default_is_not_the_human_default() {
        assert_ne!(default_dispatch_orchestration(), Orchestration::default());
        assert_eq!(Orchestration::default(), Orchestration::Full);
    }

    /// An MCP client from before DEV-440 sends no `caller_reply_to`. It must
    /// still parse: the field is a strict addition, and a create that arrives
    /// without one is a dispatch whose worker is told it has no way back —
    /// which is the honest answer, not a protocol error.
    #[test]
    fn create_without_a_reply_address_still_parses() {
        let r: CreateRequest =
            serde_json::from_str(r#"{"project":"p","name":"n","prompt":"go"}"#).expect("parses");
        assert_eq!(r.caller_reply_to, None);
    }

    /// A caller that passes no group gets a session in no group — the shape
    /// every session had before DEV-853, and the default DEV-938 relies on for
    /// dispatches that are not mode-scoped.
    #[test]
    fn create_without_a_group_is_ungrouped() {
        let r: CreateRequest =
            serde_json::from_str(r#"{"project":"p","name":"n","prompt":"go"}"#).expect("parses");
        assert_eq!(r.group, None);
    }

    /// `group` travels as a plain optional string. Asserted on the wire because
    /// DEV-938 is being built against this spelling in another repository, so a
    /// rename here breaks a consumer rather than only a test.
    #[test]
    fn create_carries_the_group_as_an_optional_string() {
        let r: CreateRequest =
            serde_json::from_str(r#"{"project":"p","name":"n","prompt":"go","group":"review"}"#)
                .expect("parses");
        assert_eq!(r.group.as_deref(), Some("review"));
    }

    fn summary() -> SessionSummary {
        SessionSummary {
            session_id: "s1".into(),
            name: "Review #1234".into(),
            project: "bakery-ui".into(),
            state: SessionState::Running,
            state_age_secs: 12,
            dispatched: true,
            depth: 1,
            reply_to: None,
            group: None,
        }
    }

    /// `sessions.list` and `sessions.status` must report the group, and must
    /// report it as `null` rather than omitting the key — a caller checking
    /// `summary["group"]` should not have to tell "ungrouped" from "this allele
    /// is too old to know about groups".
    #[test]
    fn a_summary_reports_its_group_as_null_when_absent() {
        let encoded = serde_json::to_value(summary()).expect("serialises");
        assert_eq!(encoded["group"], serde_json::Value::Null);

        let grouped = SessionSummary {
            group: Some("review".into()),
            ..summary()
        };
        assert_eq!(
            serde_json::to_value(&grouped).expect("serialises")["group"],
            "review"
        );
    }

    /// Boxing `Status`'s payload is an in-memory detail and must stay one: a
    /// consumer reads `{"result":"status","session":{…}}` either way.
    #[test]
    fn boxing_the_status_payload_does_not_reach_the_wire() {
        let response = Response::Status {
            session: Box::new(summary()),
        };
        let encoded = serde_json::to_value(&response).expect("serialises");
        assert_eq!(encoded["result"], "status");
        assert_eq!(encoded["session"]["session_id"], "s1");
        assert_eq!(
            serde_json::from_value::<Response>(encoded).expect("parses"),
            response
        );
    }

    /// The wire vocabulary is snake_case and must stay stable independently of
    /// allele's internal enum names. Asserted literally so a rename upstream
    /// breaks this test rather than a consumer.
    #[test]
    fn state_wire_values_are_stable_snake_case() {
        for (state, wire) in [
            (SessionState::Running, "\"running\""),
            (SessionState::ResponseReady, "\"response_ready\""),
            (SessionState::AwaitingInput, "\"awaiting_input\""),
            (SessionState::Idle, "\"idle\""),
            (SessionState::Suspended, "\"suspended\""),
            (SessionState::Done, "\"done\""),
        ] {
            assert_eq!(serde_json::to_string(&state).expect("serialises"), wire);
        }
    }

    #[test]
    fn error_codes_are_stable_snake_case() {
        assert_eq!(
            serde_json::to_string(&ErrorCode::PromptDeliveryUnconfirmed).expect("serialises"),
            "\"prompt_delivery_unconfirmed\""
        );
        assert_eq!(
            serde_json::to_string(&ErrorCode::CapacityExceeded).expect("serialises"),
            "\"capacity_exceeded\""
        );
    }

    /// Every internal status has a wire equivalent. If allele grows a variant,
    /// the `From` impl stops compiling — this test documents that the mapping
    /// is total rather than lossy.
    #[test]
    fn every_internal_status_maps_to_a_wire_state() {
        for (internal, wire) in [
            (SessionStatus::Running, SessionState::Running),
            (SessionStatus::ResponseReady, SessionState::ResponseReady),
            (SessionStatus::AwaitingInput, SessionState::AwaitingInput),
            (SessionStatus::Idle, SessionState::Idle),
            (SessionStatus::Suspended, SessionState::Suspended),
            (SessionStatus::Done, SessionState::Done),
        ] {
            assert_eq!(SessionState::from(internal), wire);
        }
    }

    /// The decision ops' wire spelling (DEV-1267). The caller id is optional on
    /// the wire: a request without one parses and is refused by the handler.
    #[test]
    fn decision_ops_round_trip_over_the_wire() {
        let post: Request = serde_json::from_str(
            r#"{"op":"decisions_post","question":"Q?","options":["a","b"],"assumed":1}"#,
        )
        .expect("parses");
        match &post {
            Request::DecisionsPost(p) => {
                assert_eq!(p.assumed, 1);
                assert!(p.unblocks.is_empty());
                assert_eq!(p.caller_session_id, None);
            }
            other => panic!("parsed as {other:?}"),
        }
        for r in [
            post,
            Request::DecisionsList {
                caller_session_id: Some("c".into()),
            },
            Request::DecisionsWithdraw {
                id: "d1".into(),
                caller_session_id: None,
            },
        ] {
            let line = serde_json::to_string(&r).expect("serialises");
            assert_eq!(serde_json::from_str::<Request>(&line).expect("parses"), r);
        }
        assert_eq!(
            serde_json::to_value(Request::DecisionsList {
                caller_session_id: None
            })
            .unwrap()["op"],
            "decisions_list"
        );
    }
}
