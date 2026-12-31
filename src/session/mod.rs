use gpui::*;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use crate::terminal::TerminalView;

mod handover;
pub(crate) mod keep_awake;
/// What closing an idle session would lose, and "Put N to rest" (DEV-1260).
pub(crate) mod rest;

pub use handover::{Handover, Predecessor, Successor};

/// How much of the project's orchestration a session runs (DEV-415).
///
/// DEV-400 shipped this as a single `skip_orchestration` bool, which bundled
/// two independent decisions. A dispatched — or hand-started — session often
/// needs the `startup` command (provision a database so tests can run) while
/// emphatically not wanting the drawer terminals (a server, a queue worker, a
/// scheduler and a bundler it will never look at).
///
/// Deliberately three states rather than two independent flags: terminals
/// without the startup command that prepares what they run against is not a
/// shape anyone wants, so the type refuses to express it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Orchestration {
    /// The project's whole setup: `startup`, drawer terminals, preview URL,
    /// and `shutdown` when the session is discarded.
    #[default]
    Full,
    /// `startup` (and `shutdown` on discard), but no drawer terminals and no
    /// preview. What a dispatched session asks for when its tests need the
    /// project's services standing up first.
    StartupOnly,
    /// None of it. The dispatched-session default: a worker gets a workspace
    /// and a branch, and nothing of the project's runs behind it unless it
    /// asked.
    Nothing,
}

impl Orchestration {
    /// Whether the project's `startup` command runs at creation and resume —
    /// and, symmetrically, whether `shutdown` runs on discard.
    pub fn runs_startup(self) -> bool {
        !matches!(self, Orchestration::Nothing)
    }

    /// Whether the drawer terminals and the preview URL are set up. The
    /// preview follows the terminals rather than the startup command: it
    /// points at a dev server that only the terminals bring up, so a preview
    /// without them would just be a broken link.
    pub fn runs_terminals(self) -> bool {
        matches!(self, Orchestration::Full)
    }
}

/// Who started a session (DEV-415).
///
/// Persisted, because the dispatched-session cap and the depth limit both key
/// off it and both must survive a restart — an orchestrator that could reset
/// the count by relaunching allele is not capped.
///
/// The brief's non-goal is "anything the human cannot see": an orchestrator
/// quietly running a fleet is worse than the manual version even when it is
/// faster. So this is rendered in the sidebar, not merely recorded.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SessionOrigin {
    /// Started by a human, through the UI.
    #[default]
    Human,
    /// Started by another session, through the control socket.
    Dispatched {
        /// The creating session's stable allele id. Used for attribution and
        /// the sidebar; deliberately *not* used to compute depth, since the
        /// chain breaks as soon as an ancestor is deleted.
        by_session_id: String,
        /// The creating session's label at dispatch time, so the sidebar can
        /// attribute without a lookup that may no longer resolve.
        by_label: String,
        /// Denormalised and immutable: 1 for a session dispatched by a
        /// human's session, 2 for a child of that, and so on.
        ///
        /// Stored rather than walked because enforcement must keep working
        /// when the ancestor is gone. Derived by allele from the creating
        /// session — never accepted from a caller, because anything a
        /// dispatched session can assert about its own depth is something it
        /// can be wrong about, and the sessions doing the asserting are the
        /// ones running the rule that causes the recursion.
        ///
        /// It counts on this Mac only: a session that a paired Mac's agent
        /// started is 1 here, however long its [`chain`](Self::Dispatched::chain).
        depth: u8,
        /// Who started whom up to this session, the first one first and the
        /// creating session last, across Macs (DEV-2199). To show and to log;
        /// nothing is refused by it. Empty for one from an older Allele.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        chain: Vec<Ancestor>,
    },
}

/// The most links of a chain that are kept. The oldest go.
const CHAIN_MAX: usize = 16;

/// A session that started another, as it was called then.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Ancestor {
    pub session_id: String,
    pub name: String,
    /// The paired Mac it is on, by its name on the Mac that wrote this down.
    /// Absent for one on that same Mac.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
}

impl std::fmt::Display for Ancestor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.machine {
            Some(machine) => write!(f, "{} ({machine})", self.name),
            None => f.write_str(&self.name),
        }
    }
}

/// `chain` as the paired Mac `machine` sent it, fit to keep: whoever has no Mac
/// in it is on that one, and so is the last, who asked for this session. The
/// name is this Mac's for the other; the rest is what the other says.
pub fn chain_from(machine: &str, chain: Vec<Ancestor>) -> Vec<Ancestor> {
    let plain = |s: &str| -> String {
        let shown = s.chars().filter(|c| !c.is_control());
        shown.take(80).collect()
    };
    let skip = chain.len().saturating_sub(CHAIN_MAX);
    let last = chain.len().saturating_sub(1);
    let link = |(n, a): (usize, Ancestor)| Ancestor {
        session_id: plain(&a.session_id),
        name: plain(&a.name),
        machine: Some(plain(match a.machine.as_deref() {
            Some(other) if n < last => other,
            _ => machine,
        })),
    };
    chain.into_iter().enumerate().skip(skip).map(link).collect()
}

impl SessionOrigin {
    /// The chain that a session started by this one, `session_id`, begins with.
    pub fn chain_through(&self, session_id: &str, name: &str) -> Vec<Ancestor> {
        let mut chain = self.chain().to_vec();
        chain.push(Ancestor {
            session_id: session_id.to_string(),
            name: name.to_string(),
            machine: None,
        });
        let over = chain.len().saturating_sub(CHAIN_MAX);
        chain.drain(..over);
        chain
    }

    /// Who started whom up to this session.
    pub fn chain(&self) -> &[Ancestor] {
        match self {
            SessionOrigin::Human => &[],
            SessionOrigin::Dispatched { chain, .. } => chain,
        }
    }

    /// 0 for a human-started session; the dispatch depth otherwise.
    pub fn depth(&self) -> u8 {
        match self {
            SessionOrigin::Human => 0,
            SessionOrigin::Dispatched { depth, .. } => *depth,
        }
    }

    pub fn is_dispatched(&self) -> bool {
        matches!(self, SessionOrigin::Dispatched { .. })
    }

    /// The creating session's label, for display.
    pub fn dispatched_by(&self) -> Option<&str> {
        match self {
            SessionOrigin::Human => None,
            SessionOrigin::Dispatched { by_label, .. } => Some(by_label.as_str()),
        }
    }
}

impl Session {
    /// Whether it counts towards `max_sessions`.
    pub fn counts_as_dispatched(&self) -> bool {
        let counted = |from: &Predecessor| from.counted;
        self.origin.is_dispatched() || self.handover.from.as_ref().is_some_and(counted)
    }
}

/// Cached context from the most recent PreToolUse hook event. PreToolUse
/// fires before the permission Notification, so we stash it here and pull
/// the tool details when the Notification arrives.
#[derive(Debug, Clone, PartialEq)]
pub struct PreToolUseContext {
    pub tool_name: String,
    pub tool_input: Option<serde_json::Value>,
}

/// Why a session in `AwaitingInput` is waiting (DEV-788).
///
/// `AwaitingInput` is one status because Claude Code's `Notification` hook is
/// one event. It covers three situations with very different urgency, and
/// until this existed they all rendered the same peach triangle — so at
/// twenty-odd concurrent sessions the only way to find the one that was
/// actually blocking was to click through all of them.
///
/// Deliberately *not* new [`SessionStatus`] variants: those reach the
/// serde-persisted `PersistedSession::last_known_status`, the dispatch wire
/// protocol, and sync metadata, and would break any MCP consumer pinned to
/// the current `awaiting_input` string. The kind is a render-layer concern,
/// so it rides on the attention context instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttentionKind {
    /// Claude is blocked on a permission prompt. Enter grants it. Act now.
    Permission,
    /// Claude is blocked on a tool that asks a *question* — `AskUserQuestion`,
    /// `ExitPlanMode`. Enter does not "allow" anything here; it picks whichever
    /// option the TUI has highlighted, which is why these must never be
    /// offered the Allow button.
    Question,
    /// Nothing is blocked. Claude has finished and is waiting to be given
    /// something to do. The least urgent of the three.
    Idle,
}

impl AttentionKind {
    /// SVG icon name. Shapes are distinct per kind for the same reason
    /// [`SessionStatus::icon_name`] gives: state must read without colour
    /// vision.
    pub fn icon_name(&self) -> &'static str {
        use crate::icon::name;
        match self {
            AttentionKind::Permission => name::LOCK,
            AttentionKind::Question => name::HELP_CIRCLE,
            AttentionKind::Idle => name::CIRCLE,
        }
    }

    pub fn color(&self) -> gpui::Hsla {
        let t = crate::theme::theme();
        match self {
            // Keeps `attention` (peach): what used to look urgent and *was*
            // urgent still looks the same, so the change reads as the other
            // two kinds moving away from it rather than everything shifting.
            AttentionKind::Permission => t.attention,
            AttentionKind::Question => t.info,
            // Recedes on purpose. Nothing is blocked, so nothing should shout.
            AttentionKind::Idle => t.text_dim,
        }
    }

    /// Short row label for the attention bar.
    pub fn label(&self) -> &'static str {
        match self {
            AttentionKind::Permission => "needs permission",
            AttentionKind::Question => "waiting on your answer",
            AttentionKind::Idle => "waiting for a prompt",
        }
    }

    /// Whether the agent is genuinely stuck until a human acts.
    ///
    /// Drives the attention bar's headline count and the sidebar's
    /// attention-first sort. `Idle` is excluded: a session with nothing to do
    /// is not a blocker, and counting it as one is what made a bar reading
    /// "18 sessions waiting for your input" impossible to triage.
    pub fn is_blocking(&self) -> bool {
        !matches!(self, AttentionKind::Idle)
    }
}

/// Tools that block on an *answer* rather than a permission grant.
///
/// These arrive as `"Claude needs your permission"` like any other prompt (49
/// of 364 permission notifications in a 156-session sample were
/// `AskUserQuestion`), so the message cannot separate them — only the tool
/// name can.
fn is_question_tool(tool: &str) -> bool {
    matches!(tool, "AskUserQuestion" | "ExitPlanMode")
}

/// Classify an `AwaitingInput` wait from the notification message and the
/// tool cached by the preceding `PreToolUse`.
///
/// Ordering is driven by what Claude Code actually emits, measured over
/// ~3,300 notification events across 156 session logs on 29 September 2026:
///
/// | message | count | cached tool |
/// |---|---|---|
/// | `Claude is waiting for your input` | 2,870 | empty in 2,858 |
/// | `Claude needs your permission`     | 364   | the blocked tool in 361 |
/// | *(absent)*                         | 107   | empty in 88 |
///
/// The message is therefore the *strongest* signal and is consulted first —
/// it correctly overrides a cache that a missing `PostToolUse` left stale
/// (observed: an idle nudge with `Bash` still cached).
///
/// It is not consulted *alone*, because it is Claude Code's UI copy and an
/// upstream rewording would silently reclassify every permission prompt with
/// no test failing. Unrecognised copy — including third-party `Notification`
/// output such as a TTS plugin's "finished" announcement — falls through to
/// the structural signal: a tool still in the cache means something is
/// blocked on it, an empty cache means nothing is.
pub fn classify_attention(tool_name: Option<&str>, message: Option<&str>) -> AttentionKind {
    let msg = message.unwrap_or_default().to_ascii_lowercase();

    // Recognised idle copy wins outright, even over a stale cache.
    if msg.contains("waiting for your input") {
        return AttentionKind::Idle;
    }
    // A question tool is a question whatever the message says.
    if tool_name.map(is_question_tool).unwrap_or(false) {
        return AttentionKind::Question;
    }
    if msg.contains("permission") || msg.contains("approval") {
        return AttentionKind::Permission;
    }
    // Unrecognised or absent copy: trust the cache.
    if tool_name.is_some() {
        AttentionKind::Permission
    } else {
        AttentionKind::Idle
    }
}

/// Rich context about what a session is waiting for when in `AwaitingInput`
/// state. Populated from the hook payload on Notification events, cleared
/// when the session transitions out of AwaitingInput.
#[derive(Debug, Clone)]
pub struct AttentionContext {
    /// Why the session is waiting. Computed once, at the moment the context
    /// is built, because the tool name it depends on is *consumed* out of
    /// `last_pre_tool_use` there and is not available to a later caller.
    pub kind: AttentionKind,
    /// The tool Claude wants to run (e.g. "Bash", "Edit", "Read").
    pub tool_name: Option<String>,
    /// Brief summary of the tool input (e.g. "npm install", "src/main.rs").
    pub tool_input_summary: Option<String>,
    /// Notification message text from Claude Code.
    pub message: Option<String>,
    /// The prompt normalised the way the permission card reads it (DEV-34):
    /// purpose and the raw target (the whole command, not its description).
    /// `None` when the tool's input was not seen. The catch-up strip draws
    /// its permission row from this (DEV-1353).
    pub request: Option<crate::rich::permissions::PermissionRequest>,
    /// What Claude asks, when it opened its question menu (DEV-1983).
    pub menu: Option<crate::terminal::question_menu::Menu>,
    /// Names this one prompt (DEV-1272). A fresh number every time the
    /// session starts waiting, so a paired Mac's Allow or Deny can say which
    /// prompt it answers, and the host can refuse a click on one that has
    /// since gone. See [`next_prompt_id`].
    pub prompt_id: u64,
}

/// A number no earlier prompt in this run of Allele had, and almost surely
/// none in an earlier run either: the count starts from a random point, so a
/// click sent to a host that has since restarted does not match a new
/// prompt that happens to share its place in the count.
pub fn next_prompt_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::OnceLock;
    static NEXT: OnceLock<AtomicU64> = OnceLock::new();
    NEXT.get_or_init(|| {
        // 52 random bits: room to count up for ever, and still exact as a
        // JSON number on any reader.
        AtomicU64::new((uuid::Uuid::new_v4().as_u64_pair().0 >> 12).max(1))
    })
    .fetch_add(1, Ordering::Relaxed)
}

impl AttentionContext {
    /// The message, but only when it says something the row does not already.
    ///
    /// Claude Code's own two strings are generic — "Claude needs your
    /// permission", "Claude is waiting for your input" — and
    /// [`AttentionKind::label`] states the same thing more briefly, so
    /// echoing them wastes the one line of horizontal space the attention bar
    /// has. Anything else came from a third-party `Notification` hook (a TTS
    /// plugin's announcement, a review bot's summary) and is the only place
    /// that content appears in the UI at all.
    pub fn informative_message(&self) -> Option<&str> {
        let msg = self.message.as_deref()?.trim();
        if msg.is_empty() {
            return None;
        }
        let lower = msg.to_ascii_lowercase();
        if lower.contains("waiting for your input") || lower.contains("needs your permission") {
            return None;
        }
        Some(msg)
    }
}

/// Away's per-session record (DEV-1157). Lives on the session, not in a map
/// on `AppState`, so it goes away with the session and cannot go stale.
///
/// Both pids are the agent's child pid. Keying on the process rather than on a
/// flag is what makes a resume start clean: a respawned agent has a new pid,
/// so it counts as not-yet-heard-from and not-yet-sent-to without anyone
/// remembering to reset anything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteControlState {
    /// Away asked for remote control while it was not safe to type; deliver
    /// on the first poll tick at which it is.
    pub queued: bool,
    /// The process `/remote-control` was delivered to. A second delivery
    /// opens Claude Code's Remote Control menu and leaves the session in it.
    pub sent_to_pid: Option<u32>,
    /// The process Allele has received a hook event from. Until then a new
    /// session's `Idle` is only the initial value, and the agent may be
    /// sitting on a startup dialog (MCP approval, onboarding) where Enter
    /// picks an option.
    pub heard_from_pid: Option<u32>,
}

/// Status of a session
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionStatus {
    Running,
    Idle,
    Done,
    /// Rehydrated from disk — no PTY attached yet. Click to cold-resume.
    Suspended,
    /// Highest-priority attention state. Claude is blocked on a permission
    /// prompt or a Notification-hook-level wait. User must act to unblock.
    AwaitingInput,
    /// Medium-priority attention state. Claude finished a response turn
    /// (Stop hook). User should review and provide the next prompt.
    ResponseReady,
}

impl SessionStatus {
    /// SVG icon name for this status (assets/icons/svg/). Shapes are
    /// distinct per status so state reads without color vision.
    pub fn icon_name(&self) -> &'static str {
        use crate::icon::name;
        match self {
            SessionStatus::Running => name::CIRCLE_FILL,
            SessionStatus::Idle => name::CIRCLE,
            SessionStatus::Done => name::CHECK,
            SessionStatus::Suspended => name::PAUSE,
            SessionStatus::AwaitingInput => name::ALERT_TRIANGLE,
            SessionStatus::ResponseReady => name::STAR_FILL,
        }
    }

    pub fn color(&self) -> gpui::Hsla {
        let t = crate::theme::theme();
        match self {
            SessionStatus::Running => t.success,
            SessionStatus::Idle => t.warning,
            SessionStatus::Done => t.text_faint,
            SessionStatus::Suspended => t.accent,
            SessionStatus::AwaitingInput => t.attention, // urgent, blocker
            SessionStatus::ResponseReady => t.ready,     // done, review
        }
    }

    /// Whether the session's runtime timer should be accruing in this status.
    ///
    /// The timer runs whenever the session is "on" — i.e. has (or had) a live
    /// PTY attached — regardless of whether the agent is actively producing
    /// output. Only `Suspended` (paused, PTY killed) and `Done` (ended, PTY
    /// exited) freeze the clock.
    pub fn counts_toward_runtime(&self) -> bool {
        !matches!(self, SessionStatus::Suspended | SessionStatus::Done)
    }

    /// Whether this session still has a live agent behind it.
    ///
    /// `Suspended` (PTY killed, cold-resumes on click) and `Done` (the agent
    /// process exited, leaving dead scrollback) are both inert — the row's
    /// primary action for either is "Resume session". Everything else is a
    /// session you can type into right now.
    ///
    /// Backs the sidebar's active-only filter (DEV-295). Kept separate from
    /// [`Self::counts_toward_runtime`]: the two predicates happen to agree
    /// today but answer different questions (*is it live* vs *is the clock
    /// running*), so they are free to diverge.
    pub fn is_active(&self) -> bool {
        !matches!(self, SessionStatus::Suspended | SessionStatus::Done)
    }
}

/// One named drawer terminal tab.
pub struct DrawerTab {
    pub view: Entity<TerminalView>,
    pub name: String,
    /// The project-configured command this tab was spawned to run, already
    /// port-substituted. `None` for a tab the user opened by hand.
    ///
    /// Kept so the tab can be parked — killed to reclaim memory — and brought
    /// back running the same thing. Without it a restored tab is a bare shell,
    /// which is all `pending_drawer_tab_names` could restore before DEV-445:
    /// fine for a name, useless for a dev server.
    pub replay: Option<String>,
    /// Shared handle to the terminal's "the user has typed here" flag.
    ///
    /// A tab someone has driven by hand is not safe to park. Whatever is
    /// running in it is not what `replay` would bring back, so parking it
    /// would kill work with no way to restore it.
    ///
    /// Held as a shared flag rather than read back through the entity so that
    /// [`Session::tab_parkability`] needs no `Context`.
    pub user_typed: Arc<AtomicBool>,
}

impl DrawerTab {
    /// Whether the user has typed into this tab since it was spawned.
    pub fn user_typed(&self) -> bool {
        self.user_typed.load(Ordering::Relaxed)
    }
}

/// One drawer tab's parkability inputs, lifted out of the GPUI entity so the
/// DEV-445 policy is a pure function over plain data — testable without a
/// window, and stated in exactly one place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TabParkability {
    pub has_replay: bool,
    pub user_typed: bool,
}

/// Whether a drawer with these tabs, on a session in this status, may be
/// parked to reclaim memory (DEV-445).
///
/// All-or-nothing per session: a half-parked drawer — some tabs alive, some
/// gone — reads as a crash rather than a deliberate saving, so a single
/// unparkable tab protects the whole drawer.
///
/// A tab qualifies only if it has a `replay` command and the user has not
/// typed into it. Both conditions answer one question: can we bring this back
/// as it was? A hand-opened shell cannot be, and neither can a configured tab
/// someone has since interrupted and used for something else.
///
/// `Running` is excluded because an agent mid-turn may be driving tests
/// against the very server we would kill. Every other status is quiescent —
/// nothing of the user's is in flight behind it.
/// `startup_in_flight` covers the window `status` cannot see: the project's
/// `startup` command has a 300s timeout, and the drawer terminals are spawned
/// only after it returns. Parking in that window records an empty tab list and
/// then has live tabs pushed into it, leaving the session both parked and live
/// — the one state the `parked_drawer_tabs` invariant forbids.
pub fn drawer_is_parkable(
    status: SessionStatus,
    startup_in_flight: bool,
    tabs: &[TabParkability],
) -> bool {
    !tabs.is_empty()
        && status != SessionStatus::Running
        && !startup_in_flight
        && tabs.iter().all(|t| t.has_replay && !t.user_typed)
}

/// Whether the idle reaper should park this drawer now.
///
/// Kept separate from [`drawer_is_parkable`] so the two questions stay
/// distinct: *may* we park this — is it restorable, is anything in flight —
/// versus *should* we park it yet. The first is a safety property and must
/// never be weakened; the second is a policy knob the user sets.
///
/// `threshold` of `None` means parking is disabled, which is the default.
pub fn should_park_drawer(
    status: SessionStatus,
    startup_in_flight: bool,
    tabs: &[TabParkability],
    unfocused_for: Duration,
    threshold: Option<Duration>,
) -> bool {
    let Some(threshold) = threshold else {
        return false;
    };
    unfocused_for >= threshold && drawer_is_parkable(status, startup_in_flight, tabs)
}

/// A drawer tab that is not currently running — either restored from
/// `state.json` and not yet materialised, or parked to reclaim memory.
///
/// Deliberately one type for both cases. Parking is not a new mechanism; it
/// is the existing lazy-materialisation path made lossless (DEV-445).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParkedTab {
    pub name: String,
    /// Command to replay on materialisation. `None` restores a bare shell,
    /// which is all a pre-DEV-445 `state.json` can tell us.
    pub replay: Option<String>,
}

impl ParkedTab {
    /// A parked tab carrying no command — what a legacy `drawer_tab_names`
    /// entry rehydrates to.
    pub fn bare(name: String) -> Self {
        Self { name, replay: None }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationErrorKind {
    Resume,
    /// The per-project `startup` command timed out and was killed. Retry
    /// re-runs `apply_project_config` for the session.
    Startup,
}

#[derive(Debug, Clone)]
pub struct OperationError {
    pub kind: OperationErrorKind,
    pub message: String,
}

/// How long a success confirmation stays under a session title before it
/// stops being true enough to show. Matches the pull-warning banner's
/// auto-dismiss so transient feedback reads consistently across the app.
pub const OPERATION_RESULT_TTL: Duration = Duration::from_secs(8);

/// Outcome message for the latest operation on a session, shown as the
/// sidebar row's subtitle.
///
/// Two flavours, distinguished by `expires_at`:
///
/// - **Transient** (`Some`) — a confirmation that something *happened*, e.g.
///   "Session folder created.". A past event is not a state, so it
///   ages out; leaving it in place makes a four-day-old row read as if the
///   clone just finished.
/// - **Durable** (`None`) — a description of a condition that *remains true*,
///   e.g. a failed clone meaning the session has no workspace isolation and
///   is editing the project source. That warning must not disappear.
#[derive(Debug, Clone)]
pub struct OperationResult {
    pub message: String,
    /// When the message stops being displayed. `None` means never.
    pub expires_at: Option<SystemTime>,
}

impl OperationResult {
    /// A confirmation that ages out after [`OPERATION_RESULT_TTL`].
    pub fn transient(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            expires_at: Some(SystemTime::now() + OPERATION_RESULT_TTL),
        }
    }

    /// A message describing an ongoing condition. Shown until replaced.
    pub fn durable(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            expires_at: None,
        }
    }

    /// The message, or `None` once `now` is past the expiry.
    pub fn message_at(&self, now: SystemTime) -> Option<&str> {
        match self.expires_at {
            Some(expiry) if now >= expiry => None,
            _ => Some(&self.message),
        }
    }
}

/// A single Claude Code session.
///
/// `terminal_view` is `None` for sessions that were rehydrated from
/// `state.json` on startup — those sessions are in `Suspended` status
/// and have no PTY attached until the user explicitly resumes them.
pub struct Session {
    /// Stable UUID — the workspace identity. Names the clone dir
    /// (`~/.allele/sessions/<proj>/<id[..8]>`), the git branch, and the
    /// `.allele-session` marker. Also the value passed to Claude as
    /// `--session-id` when the session is first created. Persisted to
    /// `state.json`. NEVER mutated after creation — `/clear` rotates the
    /// *Claude* conversation, not the workspace (see `claude_session_id`).
    pub id: String,
    /// The Claude conversation currently backing this workspace. Starts
    /// equal to `id`; a `/clear` (or `/compact`) makes Claude Code rotate to
    /// a fresh session id + transcript `.jsonl`, and we re-point this field
    /// there (learned from the hook payload's cwd — see `apply_hook_event`).
    /// `None` means "same as `id`" — the common case and the back-compat
    /// default for sessions persisted before this field existed. Read via
    /// [`Session::claude_session_id`]; it is what `--resume`, hook-event
    /// matching, and the transcript tailer key off.
    pub claude_session_id: Option<String>,
    pub label: String,
    pub terminal_view: Option<Entity<TerminalView>>,
    pub status: SessionStatus,
    /// Wall-clock time the session was originally started. Serialisable.
    pub started_at: SystemTime,
    /// When its agent was last launched, by creating or resuming it. `None`
    /// until this run of Allele has done so.
    pub launched_at: Option<SystemTime>,
    /// When `status` last changed. Not persisted — a rehydrated session's
    /// state age starts at its resume, which is the only honest reading.
    ///
    /// Exists so a dispatch caller can be told "blocked for 40 minutes"
    /// rather than "blocked": at twenty concurrent sessions the first is
    /// actionable and the second is only a state. See DEV-415.
    pub status_since: SystemTime,
    /// Updated whenever we observe activity on the session (or on rehydrate).
    pub last_active: SystemTime,
    /// APFS clone path for this session. `None` means the session runs
    /// directly in the project source (fallback mode).
    pub clone_path: Option<PathBuf>,
    /// Per-session drawer terminals (plain shell). Multiple named tabs.
    /// Empty until the drawer is first toggled open.
    pub drawer_tabs: Vec<DrawerTab>,
    /// Index into `drawer_tabs` for the currently shown tab.
    pub drawer_active_tab: usize,
    /// Drawer tabs that are not running: restored from `state.json` and not
    /// yet opened, or parked by the idle reaper (DEV-445). Materialised — and
    /// consumed — by `ensure_drawer_tabs`.
    ///
    /// Invariant: this and `drawer_tabs` are never both non-empty. A drawer
    /// tab is either running or parked, never both.
    pub parked_drawer_tabs: Vec<ParkedTab>,
    /// Last time this session was the focused one. Refreshed continuously
    /// while focused, so `now - last_focused_at` is exactly "unfocused for".
    ///
    /// Not persisted: a rehydrated session has no live drawer to park, so the
    /// only honest starting value is its rehydration time.
    pub last_focused_at: SystemTime,
    /// When you last looked at this session, and its work tree then
    /// (DEV-1353). Persisted; the catch-up strip measures "away" and "what
    /// changed since you looked" from it. Unlike `last_focused_at` this
    /// survives a relaunch, and it is not touched by drawer parking.
    pub viewed: crate::catch_up::ViewedMark,
    /// Set when this session was mid-turn at quit and was reopened on launch
    /// (DEV-1449). The header reads "Waiting" (or "Continuing" while Allele
    /// is about to prompt it to carry on, DEV-1499) and the catch-up strip
    /// says "Interrupted by quit". Cleared by the first hook event after it
    /// is back that means work — a prompt, a turn ending. In memory only; it
    /// describes this launch.
    pub interrupted_by_quit: Option<crate::reopen::InterruptedByQuit>,
    /// Reopened after its turn had finished (★) and before anyone picked it
    /// up (DEV-1449). While set, the SessionEnd/SessionStart pair that
    /// `claude --resume` fires puts it back to ResponseReady, not Idle.
    pub finished_before_quit: bool,
    /// Set when the drawer was parked to reclaim memory, as opposed to simply
    /// never having been opened. Drives the sidebar's parked marker, so
    /// "we killed your dev server" reads differently from "you never
    /// started one".
    pub drawer_parked_at: Option<SystemTime>,
    /// Whether the bottom drawer is visible for this session. Per-session
    /// so switching sessions preserves each session's drawer state.
    pub drawer_visible: bool,
    /// Set to `true` once `trigger_auto_naming` has been called for this
    /// session, to prevent spawning duplicate naming tasks.
    pub auto_naming_fired: bool,
    /// Port allocated for this session's `{{unique_port}}` substitution.
    /// Re-allocated on every session materialisation (creation + resume).
    /// Not persisted — the value isn't useful across app restarts because
    /// the process holding it is gone.
    pub allocated_port: Option<u16>,
    /// When `Some(deadline)`, the session was recently (re)started via
    /// `resume_session`. If the PTY exits before `deadline`, the session
    /// reverts to `Suspended` rather than flipping to `Done` — this avoids
    /// landing the user in the "Session ended" trap when `claude --resume`
    /// can't find history and exits immediately. Cleared once the deadline
    /// passes without an exit.
    pub resuming_until: Option<Instant>,
    /// Integer id of the Chrome tab linked to this session. Assigned by
    /// Chrome when we `make new tab…` via AppleScript. Stable within a
    /// Chrome process; becomes stale on Chrome restart — reconciled by
    /// recreating the tab on next sync.
    pub browser_tab_id: Option<i64>,
    /// Last URL we saw / set for the linked tab. Used when the stored tab
    /// id is stale so we can recreate the tab at the same URL.
    pub browser_last_url: Option<String>,
    /// Id of the coding agent that spawned this session (matches
    /// `AgentConfig.id` in settings). Resume uses this to re-spawn with
    /// the same adapter regardless of the current global default. `None`
    /// for pre-feature sessions — those fall back to the default.
    pub agent_id: Option<String>,
    /// Pinned sessions sort to the top of their project's session list.
    pub pinned: bool,
    /// Optional user comment displayed as a subtitle on the session row.
    pub comment: Option<String>,
    /// What the user says the session is for, in place of what its agent says.
    pub purpose: Option<String>,
    /// Optional group name this session sits under in the sidebar (DEV-853).
    ///
    /// Free text, trimmed, at most [`crate::sidebar::groups::GROUP_NAME_MAX_LEN`]
    /// characters; `None` means the session is ungrouped and renders exactly as
    /// every session did before groups existed. Stored in the owning project's
    /// spelling — assignment goes through
    /// [`crate::project::Project::intern_group`], so `Review` typed after
    /// `review` is stored as `review` and the two are one group.
    ///
    /// Scoped to one project: the same name in two projects is two groups, and
    /// nothing here is derived from who dispatched the session.
    pub group: Option<String>,
    /// How many entries the changes panel would list for this workspace.
    /// `None` until first observed — rendered as "—", never as "0 changed",
    /// so the header can't assert a clean tree it hasn't actually seen.
    ///
    /// Only ever observed for the **active** session (DEV-684): the poller
    /// stopped walking every clone, and the only reader is that session's own
    /// header. Written by the background tick *and* by `refresh_changes`, both
    /// via `git::working_tree_change_count`'s unit, so the header and the
    /// panel always agree. Display-only; never persisted.
    pub git_dirty_count: Option<usize>,
    /// Whether a `Done` or `Suspended` session can be revived with its prior
    /// conversation: its clone is still on disk *and* Claude has a history
    /// jsonl for it. `None` until first observed, so the header offers
    /// "Open session" rather than asserting a Resume it has not verified.
    ///
    /// Cached because answering it touches the filesystem twice — a stat on
    /// the clone and a scan of `~/.claude/projects` — and it used to be
    /// answered inside `render`, on every frame, for the active session. See
    /// DEV-602. Refreshed by the background poller, immediately when a PTY
    /// exits, and once at startup. Display-only; never persisted.
    pub resumable: Option<bool>,
    /// The current git branch name for this session (e.g. "fix-auth-5dc47535").
    /// Persisted to state.json for orphan cleanup identification.
    pub branch_name: Option<String>,
    /// When `true`, the user deliberately checked out (or named) a specific
    /// branch at session creation. Auto-naming still suggests a session label,
    /// but the git branch is never renamed to match it — the chosen branch
    /// stays put until the user explicitly changes it. Persisted so a rehydrated
    /// session with a placeholder label can't re-fire the rename after restart.
    pub branch_locked: bool,
    /// How much of the project's setup this session runs — the `startup`
    /// command, the drawer `terminals[]`, the `preview` URL and its linked
    /// browser tab, and the `shutdown` command on discard. The workspace clone
    /// and its branch are unaffected in every mode: a reduced session is
    /// lightweight, not degraded.
    ///
    /// Persisted, and carried through sync, because `apply_project_config` runs
    /// on every cold-resume as well as at creation. A non-persisted value would
    /// mean a suspended lightweight session spun the whole project up the next
    /// time it was clicked. See DEV-400 and DEV-415.
    pub orchestration: Orchestration,
    /// The user has explicitly chosen which conversation backs this session via
    /// the picker. Suppresses further unprompted asking: once they have decided,
    /// a newer sibling transcript is not news, it is the choice they made.
    pub conversation_choice_explicit: bool,
    /// Who started this session. See [`SessionOrigin`].
    pub origin: SessionOrigin,
    /// Whether it was handed its work, and whether it handed it on.
    pub handover: Handover,
    /// Transient: LLM-generated naming suggestions awaiting user selection
    /// (only populated in Interactive naming mode).
    pub naming_suggestions: Option<Vec<String>>,
    /// Cached tool context from the most recent PreToolUse hook event.
    /// PreToolUse always fires before a permission Notification, so this
    /// holds the tool details needed for the attention bar display.
    pub last_pre_tool_use: Option<PreToolUseContext>,
    /// The tools the session's own agent runs right now, oldest first: several
    /// can run side by side. Not a subagent's.
    pub running_tools: Vec<PreToolUseContext>,
    /// How many tokens fit in its context, once Claude Code has said.
    pub context_window: Option<u64>,
    /// Rich context about what this session is waiting for. Populated from
    /// the hook payload when a Notification fires (AwaitingInput), cleared
    /// when the session transitions to Running or any non-attention state.
    pub attention_context: Option<AttentionContext>,
    /// What Away has done for this session's agent process (DEV-1157).
    pub remote_control: RemoteControlState,
    /// Transient status line from the allele.json `startup` command.
    /// Updated line-by-line as the script runs, cleared when it finishes.
    pub startup_status: Option<String>,
    /// Total active runtime banked from all prior "on" stretches — the sum of
    /// wall-clock time the session spent in a runtime-counting status (see
    /// [`SessionStatus::counts_toward_runtime`]). Persisted. Paused and idle
    /// spans are never added here, so this is true active runtime, not age.
    pub active_accumulated: Duration,
    /// Turns this session has started in this run of Allele (DEV-1254).
    ///
    /// Counted in [`Session::set_status`], the one place a transition can be
    /// seen as it happens: incremented on entering `Running` from any state
    /// except `AwaitingInput`. Not persisted — `allele.ext/1` scopes it to an
    /// epoch, and a restart is a new epoch. It does not prove a message was
    /// read: text delivered mid-turn lands inside the current turn.
    pub turn: u64,
    /// When the last of those turns started. An Enter pressed before it is what
    /// sent the text; anything typed after may still be unsent (DEV-1805).
    pub turn_started_at: Option<SystemTime>,
    /// When `Some(t)`, the session is currently in a runtime-counting status
    /// and the live stretch began at `t`. `None` while frozen (Suspended/Done).
    /// Transient — rehydrated sessions come back Suspended, so this resets to
    /// `None` across restarts and only `active_accumulated` survives.
    pub active_since: Option<SystemTime>,
    /// Transient failure for an operation initiated from this session row.
    pub operation_error: Option<OperationError>,
    /// Completion or degraded-result message for the latest operation. May be
    /// transient (a confirmation that ages out) or durable (an ongoing
    /// condition) — see [`OperationResult`]. Read via
    /// [`Session::operation_result_message`], never directly, so the expiry
    /// is honoured.
    pub operation_result: Option<OperationResult>,
}

impl Session {
    /// Whether this session's workspace has changes the panel would list.
    ///
    /// `false` while unobserved, so a header can't offer "Review changes" for
    /// a tree nobody has looked at yet. Replaces the `git_dirty` boolean,
    /// removed in DEV-684 under a decision recorded as DEV-686 D2: one
    /// observation now serves both the count and the question, instead of a
    /// second field that could disagree with it.
    pub fn has_changes(&self) -> bool {
        self.git_dirty_count.is_some_and(|n| n > 0)
    }

    /// Create a new running session with a caller-supplied UUID.
    ///
    /// The caller's UUID becomes the session's identity *and* is passed
    /// to Claude via `--session-id` so we can later resume with `--resume <id>`.
    ///
    /// `orchestration` is required for the same reason as in
    /// [`Session::suspended_from_persisted`]: a defaulted `Full` is what a
    /// caller gets by forgetting, and forgetting runs the project's setup.
    pub fn new_with_id(
        id: String,
        label: String,
        terminal_view: Entity<TerminalView>,
        orchestration: Orchestration,
    ) -> Self {
        let now = SystemTime::now();
        Self {
            id,
            claude_session_id: None,
            label,
            terminal_view: Some(terminal_view),
            status: SessionStatus::Idle,
            started_at: now,
            launched_at: Some(now),
            status_since: now,
            last_active: now,
            // Idle is a runtime-counting status, so the clock starts now.
            active_accumulated: Duration::ZERO,
            active_since: Some(now),
            clone_path: None,
            drawer_tabs: Vec::new(),
            drawer_active_tab: 0,
            parked_drawer_tabs: Vec::new(),
            drawer_parked_at: None,
            last_focused_at: SystemTime::now(),
            viewed: Default::default(),
            interrupted_by_quit: None,
            finished_before_quit: false,
            drawer_visible: false,
            auto_naming_fired: false,
            allocated_port: None,
            resuming_until: None,
            browser_tab_id: None,
            browser_last_url: None,
            agent_id: None,
            pinned: false,
            comment: None,
            purpose: None,
            group: None,
            git_dirty_count: None,
            resumable: None,
            branch_name: None,
            branch_locked: false,
            orchestration,
            conversation_choice_explicit: false,
            origin: SessionOrigin::default(),
            handover: Handover::default(),
            naming_suggestions: None,
            last_pre_tool_use: None,
            running_tools: Vec::new(),
            context_window: None,
            attention_context: None,
            remote_control: RemoteControlState::default(),
            startup_status: None,
            operation_error: None,
            operation_result: None,
            turn: 0,
            turn_started_at: None,
        }
    }

    /// Create a Suspended session from persisted state — no PTY attached.
    ///
    /// Used on startup to rehydrate `state.json`: the session appears in the
    /// sidebar with a ⏸ icon and does not spawn any claude process until the
    /// user clicks it.
    ///
    /// `orchestration` is required rather than defaulted (DEV-1450). The
    /// default is `Full`, and every caller that forgot to copy the session's
    /// own choice across silently turned a "None" session into one that runs
    /// the whole project setup on its next resume. Making the caller say which
    /// mode it is restoring is what stops the next caller forgetting.
    pub fn suspended_from_persisted(
        id: String,
        label: String,
        started_at: SystemTime,
        last_active: SystemTime,
        active_accumulated: Duration,
        clone_path: Option<PathBuf>,
        orchestration: Orchestration,
    ) -> Self {
        Self {
            id,
            claude_session_id: None,
            label,
            terminal_view: None,
            status: SessionStatus::Suspended,
            started_at,
            launched_at: None,
            // Not `started_at`: this session has just been rehydrated, so its
            // state age is measured from the resume, not from its creation
            // days ago.
            status_since: SystemTime::now(),
            last_active,
            // Suspended is frozen, so the clock is not running; only the
            // banked runtime restored from disk carries over.
            active_accumulated,
            active_since: None,
            clone_path,
            drawer_tabs: Vec::new(),
            drawer_active_tab: 0,
            parked_drawer_tabs: Vec::new(),
            drawer_parked_at: None,
            last_focused_at: SystemTime::now(),
            viewed: Default::default(),
            interrupted_by_quit: None,
            finished_before_quit: false,
            drawer_visible: false,
            auto_naming_fired: false,
            allocated_port: None,
            resuming_until: None,
            browser_tab_id: None,
            browser_last_url: None,
            agent_id: None,
            pinned: false,
            comment: None,
            purpose: None,
            group: None,
            git_dirty_count: None,
            resumable: None,
            branch_name: None,
            branch_locked: false,
            orchestration,
            conversation_choice_explicit: false,
            origin: SessionOrigin::default(),
            handover: Handover::default(),
            naming_suggestions: None,
            last_pre_tool_use: None,
            running_tools: Vec::new(),
            context_window: None,
            attention_context: None,
            remote_control: RemoteControlState::default(),
            startup_status: None,
            operation_error: None,
            operation_result: None,
            turn: 0,
            turn_started_at: None,
        }
    }

    pub fn with_clone(mut self, clone_path: PathBuf) -> Self {
        self.clone_path = Some(clone_path);
        self
    }

    /// Restore the "user picked this conversation" flag during rehydration.
    pub fn with_conversation_choice_explicit(mut self, explicit: bool) -> Self {
        self.conversation_choice_explicit = explicit;
        self
    }

    /// Restore the persisted Claude conversation pointer during rehydration.
    /// A `None` (or an entry equal to `id`) leaves the session pointing at
    /// its stable `id`, which is correct for sessions that never `/clear`ed.
    pub fn with_claude_session_id(mut self, claude_session_id: Option<String>) -> Self {
        self.claude_session_id = claude_session_id.filter(|c| c != &self.id);
        self
    }

    /// The Claude conversation id currently backing this workspace — the
    /// value to pass to `claude --resume`, to match incoming hook events
    /// against, and to tail the transcript for. Falls back to the stable
    /// workspace `id` when no rotation has occurred.
    pub fn claude_session_id(&self) -> &str {
        self.claude_session_id.as_deref().unwrap_or(&self.id)
    }

    pub fn with_agent_id(mut self, agent_id: Option<String>) -> Self {
        self.agent_id = agent_id;
        self
    }

    /// Attach the branch name backing this session's clone. Used when
    /// restoring an archived session onto a freshly checked-out branch.
    pub fn with_branch_name(mut self, branch_name: Option<String>) -> Self {
        self.branch_name = branch_name;
        self
    }

    /// Attach persisted browser tab id and last URL during rehydration.
    /// The tab id may be stale (Chrome restart); reconciled on first sync.
    pub fn with_browser(mut self, tab_id: Option<i64>, last_url: Option<String>) -> Self {
        self.browser_tab_id = tab_id;
        self.browser_last_url = last_url;
        self
    }

    /// Attach parked drawer tabs + active index restored from disk. The tabs
    /// are spawned lazily when the drawer is first opened.
    pub fn with_drawer_tabs(mut self, tabs: Vec<ParkedTab>, active: usize) -> Self {
        if !tabs.is_empty() {
            self.drawer_active_tab = active.min(tabs.len().saturating_sub(1));
            self.parked_drawer_tabs = tabs;
        }
        self
    }

    /// Move every live drawer tab into `parked_drawer_tabs` and drop the
    /// terminals.
    ///
    /// Dropping is what kills them: `PtyTerminal`'s `Drop` closes the PTY and
    /// `killpg`s the process group, so the dev servers, queue workers and
    /// bundlers behind the tabs go with it. Nothing else here signals anything.
    ///
    /// Shared by session suspend and the DEV-445 idle reaper. Idempotent by
    /// design — parking an already-parked drawer must not overwrite the
    /// commands with an empty snapshot, which is exactly what makes the
    /// reaper safe to run on a timer.
    pub fn park_drawer_tabs(&mut self) {
        if self.drawer_tabs.is_empty() {
            return;
        }
        self.parked_drawer_tabs = self
            .drawer_tabs
            .iter()
            .map(|t| ParkedTab {
                name: t.name.clone(),
                replay: t.replay.clone(),
            })
            .collect();
        self.drawer_tabs.clear();
    }

    /// This session's live drawer tabs, reduced to what the park policy needs.
    pub fn tab_parkability(&self) -> Vec<TabParkability> {
        self.drawer_tabs
            .iter()
            .map(|t| TabParkability {
                has_replay: t.replay.is_some(),
                user_typed: t.user_typed(),
            })
            .collect()
    }

    /// Whether anything is mid-materialisation for this session.
    pub fn startup_in_flight(&self) -> bool {
        self.startup_status.is_some() || self.operation_error.is_some()
    }

    /// How long this session has been unfocused, given the last time it was
    /// the active session. The focused session's stamp is refreshed on every
    /// reaper tick, so this reads zero for whatever the user is looking at.
    pub fn unfocused_for(&self, now: SystemTime) -> Duration {
        now.duration_since(self.last_focused_at).unwrap_or_default()
    }

    /// Change the session's status, keeping the active-runtime accounting in
    /// sync. This is the ONLY sanctioned way to mutate `status` — routing all
    /// transitions through here is what guarantees the timer counts active
    /// runtime and not paused/idle wall-clock.
    ///
    /// On a live→frozen transition it banks the in-flight stretch into
    /// `active_accumulated`; on a frozen→live transition it starts a new
    /// stretch. Transitions that stay on the same side of the boundary (e.g.
    /// Running↔AwaitingInput) leave the running clock untouched.
    pub fn set_status(&mut self, new: SessionStatus) {
        // A new turn starts on entering Running — except from AwaitingInput,
        // where answering the prompt continues the turn that raised it.
        if new == SessionStatus::Running
            && !matches!(
                self.status,
                SessionStatus::Running | SessionStatus::AwaitingInput
            )
        {
            self.turn += 1;
            self.turn_started_at = Some(SystemTime::now());
        }
        // A session that stops is no longer "back and waiting" (DEV-1449).
        if matches!(new, SessionStatus::Suspended | SessionStatus::Done) {
            self.interrupted_by_quit = None;
            self.finished_before_quit = false;
        }
        let was_counting = self.status.counts_toward_runtime();
        let now_counting = new.counts_toward_runtime();
        if was_counting && !now_counting {
            // Leaving a live state — bank whatever the current stretch accrued.
            if let Some(since) = self.active_since.take() {
                self.active_accumulated += since.elapsed().unwrap_or(Duration::ZERO);
            }
        } else if !was_counting && now_counting {
            // Entering a live state — start a fresh stretch.
            self.active_since = Some(SystemTime::now());
        }
        if self.status != new {
            self.status_since = SystemTime::now();
        }
        self.status = new;
    }

    /// Keep [`Session::running_tools`] true to what the agent reports.
    pub fn note_tool_event(&mut self, kind: &str, payload: Option<&crate::hooks::HookPayload>) {
        let own = payload.filter(|p| !p.by_subagent);
        if let Some(tokens) = own.and_then(|p| p.context_window) {
            self.context_window = Some(tokens);
        }
        let tool = own.and_then(|p| {
            Some(PreToolUseContext {
                tool_name: p.tool_name.clone()?,
                tool_input: p.tool_input.clone(),
            })
        });
        match (kind, tool) {
            ("pre_tool_use", Some(tool)) => self.running_tools.push(tool),
            ("post_tool_use", Some(tool)) => {
                if let Some(at) = self.running_tools.iter().position(|t| *t == tool) {
                    self.running_tools.remove(at);
                }
            }
            // A tool that failed or was refused is only known to be over here.
            (
                "post_tool_batch" | "stop" | "user_prompt_submit" | "session_start" | "session_end",
                _,
            ) => self.running_tools.clear(),
            _ => {}
        }
    }

    /// The permission prompt it is blocked on. The one rule for offering and
    /// for sending Allow: in a question menu Enter picks an option, and at an
    /// empty prompt it answers nothing (DEV-1991).
    pub fn permission_prompt(&self) -> Option<&AttentionContext> {
        let context = self.attention_context.as_ref()?;
        let blocked = self.status == SessionStatus::AwaitingInput
            && context.kind == AttentionKind::Permission;
        blocked.then_some(context)
    }

    /// The user answered a permission prompt from Allele's own buttons, and
    /// the prompt's context is dropped either way.
    ///
    /// - **Allow** (`allowed == true`): Claude carries on with the tool, so
    ///   the session is [`SessionStatus::Running`] until its next hook.
    /// - **Deny** (`allowed == false`): Claude Code takes the Esc as "No",
    ///   ends the turn and waits at its prompt for you to say what to do
    ///   instead. That is [`SessionStatus::ResponseReady`] — the same status
    ///   a turn stopped by the user gets (DEV-432). It has to be set here:
    ///   after an Esc denial Claude Code fires no Stop hook, so nothing would
    ///   move a session marked Running ever again (DEV-1453). Not
    ///   `AwaitingInput`: that means "blocked on a question", and the
    ///   question is gone — the attention bar would offer Allow for a prompt
    ///   that no longer exists.
    ///
    /// Routed through [`Session::set_status`] so the state timestamp restarts
    /// at the answer and runtime accounting sees the transition (DEV-1244).
    pub fn resolve_permission_prompt(&mut self, allowed: bool) {
        self.set_status(if allowed {
            SessionStatus::Running
        } else {
            SessionStatus::ResponseReady
        });
        self.attention_context = None;
    }

    /// Total active runtime as a `Duration`: the banked accumulator plus the
    /// in-flight stretch if the session is currently in a counting status.
    /// Paused and completed sessions report exactly their banked runtime.
    pub fn active_runtime(&self) -> Duration {
        let mut total = self.active_accumulated;
        if let Some(since) = self.active_since {
            total += since.elapsed().unwrap_or(Duration::ZERO);
        }
        total
    }

    /// Format active runtime as a human-readable string.
    ///
    /// The value is accumulated active runtime (see [`Session::active_runtime`]),
    /// so a paused session's display stops advancing and a resumed session
    /// continues from where it left off — never the session's wall-clock age.
    /// Days are surfaced once the total reaches 24h so long-lived sessions read
    /// as e.g. "3d 5h" rather than "77h".
    /// The operation-result subtitle to show right now, or `None` if there
    /// isn't one or it has aged out. Expiry is evaluated on read rather than
    /// by a timer alone, so a dropped or delayed clear task can't strand a
    /// stale confirmation under the session title.
    pub fn operation_result_message(&self) -> Option<&str> {
        self.operation_result
            .as_ref()
            .and_then(|r| r.message_at(SystemTime::now()))
    }

    pub fn elapsed_display(&self) -> String {
        let secs = self.active_runtime().as_secs();
        if secs < 60 {
            format!("{secs}s")
        } else if secs < 3600 {
            format!("{}m {}s", secs / 60, secs % 60)
        } else if secs < 86_400 {
            format!("{}h {}m", secs / 3600, (secs % 3600) / 60)
        } else {
            format!("{}d {}h", secs / 86_400, (secs % 86_400) / 3600)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        drawer_is_parkable, should_park_drawer, Orchestration, SessionStatus, TabParkability,
    };

    /// A configured tab nobody has touched — the only shape that is safe to
    /// kill and bring back.
    fn clean() -> TabParkability {
        TabParkability {
            has_replay: true,
            user_typed: false,
        }
    }

    const IDLE: SessionStatus = SessionStatus::Idle;

    #[test]
    fn a_clean_configured_drawer_is_parkable() {
        assert!(drawer_is_parkable(IDLE, false, &[clean(), clean()]));
    }

    /// A hand-opened tab has no command to replay, so parking it would kill
    /// whatever the user was doing with nothing to restore it to. One such tab
    /// protects the whole drawer — a half-parked drawer reads as a crash.
    #[test]
    fn one_tab_without_a_command_protects_the_whole_drawer() {
        let hand_opened = TabParkability {
            has_replay: false,
            user_typed: false,
        };
        assert!(!drawer_is_parkable(IDLE, false, &[clean(), hand_opened]));
    }

    /// The user Ctrl-C'd the dev server and used the tab for something else.
    /// Replaying the configured command would not restore what is there.
    #[test]
    fn a_tab_the_user_typed_into_is_never_parked() {
        let taken_over = TabParkability {
            has_replay: true,
            user_typed: true,
        };
        assert!(!drawer_is_parkable(IDLE, false, &[taken_over]));
    }

    /// An agent mid-turn may be driving tests against the very server we would
    /// kill.
    #[test]
    fn a_running_session_is_never_parked() {
        assert!(!drawer_is_parkable(
            SessionStatus::Running,
            false,
            &[clean()]
        ));
    }

    /// The drawer terminals are spawned only after `startup` returns, and that
    /// has a 300s timeout. Parking inside that window records an empty tab list
    /// and then has live tabs pushed into it — leaving the session both parked
    /// and live, which is the one state the invariant forbids.
    #[test]
    fn a_session_mid_startup_is_never_parked() {
        assert!(!drawer_is_parkable(IDLE, true, &[clean()]));
    }

    #[test]
    fn an_empty_drawer_has_nothing_to_park() {
        assert!(!drawer_is_parkable(IDLE, false, &[]));
    }

    /// Parking is off unless the user asks for it. A feature that kills real
    /// processes does not get a default.
    #[test]
    fn parking_is_disabled_without_a_threshold() {
        assert!(!should_park_drawer(
            IDLE,
            false,
            &[clean()],
            Duration::from_secs(86_400),
            None,
        ));
    }

    #[test]
    fn parking_waits_for_the_threshold() {
        let ten_min = Some(Duration::from_secs(600));
        assert!(!should_park_drawer(
            IDLE,
            false,
            &[clean()],
            Duration::from_secs(599),
            ten_min
        ));
        assert!(should_park_drawer(
            IDLE,
            false,
            &[clean()],
            Duration::from_secs(600),
            ten_min
        ));
    }

    /// Safety beats policy: an elapsed threshold never overrides a drawer that
    /// cannot be faithfully restored.
    #[test]
    fn the_threshold_does_not_override_safety() {
        assert!(!should_park_drawer(
            SessionStatus::Running,
            false,
            &[clean()],
            Duration::from_secs(86_400),
            Some(Duration::from_secs(600)),
        ));
    }

    /// The middle state is the whole point of the split: the startup command
    /// runs (so a database is provisioned and tests can run) while the drawer
    /// terminals — a server, a queue worker, a scheduler, a bundler — do not.
    #[test]
    fn startup_only_runs_startup_but_not_terminals() {
        assert!(Orchestration::StartupOnly.runs_startup());
        assert!(!Orchestration::StartupOnly.runs_terminals());
    }

    #[test]
    fn full_runs_everything_and_nothing_runs_nothing() {
        assert!(Orchestration::Full.runs_startup());
        assert!(Orchestration::Full.runs_terminals());
        assert!(!Orchestration::Nothing.runs_startup());
        assert!(!Orchestration::Nothing.runs_terminals());
    }

    /// Terminals imply startup in every mode — the type cannot express
    /// "terminals without the command that prepares what they run against".
    #[test]
    fn terminals_always_imply_startup() {
        for mode in [
            Orchestration::Full,
            Orchestration::StartupOnly,
            Orchestration::Nothing,
        ] {
            assert!(
                !mode.runs_terminals() || mode.runs_startup(),
                "{mode:?} would spawn terminals without running startup"
            );
        }
    }

    /// Unspecified means the project's full setup — the behaviour every
    /// session had before any of this existed.
    #[test]
    fn default_is_full() {
        assert_eq!(Orchestration::default(), Orchestration::Full);
    }

    // Import Session explicitly rather than `use super::*` — this module's
    // parent does `use gpui::*`, whose glob would shadow the standard
    // `#[test]` attribute with gpui's own `test` macro.
    use super::{OperationResult, Session, OPERATION_RESULT_TTL};
    use std::time::{Duration, SystemTime};

    fn sample(id: &str) -> Session {
        let now = SystemTime::now();
        Session::suspended_from_persisted(
            id.to_string(),
            "L".into(),
            now,
            now,
            std::time::Duration::ZERO,
            None,
            crate::session::Orchestration::Full,
        )
    }

    #[test]
    fn claude_session_id_falls_back_to_workspace_id() {
        let s = sample("workspace-abc");
        // No rotation yet → the Claude conversation is the workspace id itself.
        assert_eq!(s.claude_session_id(), "workspace-abc");
    }

    #[test]
    fn claude_session_id_uses_rotated_pointer() {
        let mut s = sample("workspace-abc");
        s.claude_session_id = Some("rotated-xyz".into());
        assert_eq!(s.claude_session_id(), "rotated-xyz");
        // The stable workspace identity is untouched by the rotation.
        assert_eq!(s.id, "workspace-abc");
    }

    #[test]
    fn with_claude_session_id_drops_redundant_equal_pointer() {
        // A persisted pointer equal to id is normalised away to None so we
        // don't carry a redundant override for never-cleared sessions.
        let s = sample("workspace-abc").with_claude_session_id(Some("workspace-abc".into()));
        assert_eq!(s.claude_session_id, None);
        assert_eq!(s.claude_session_id(), "workspace-abc");
    }

    #[test]
    fn with_claude_session_id_keeps_divergent_pointer() {
        let s = sample("workspace-abc").with_claude_session_id(Some("rotated-xyz".into()));
        assert_eq!(s.claude_session_id.as_deref(), Some("rotated-xyz"));
    }

    // --- Operation-result subtitle ---------------------------------------

    #[test]
    fn transient_result_disappears_once_expired() {
        // "Session folder created." is a past event, not a state: it
        // must not sit under the title for the life of the session.
        let r = OperationResult::transient("Session folder created.");
        let created = r.expires_at.unwrap() - OPERATION_RESULT_TTL;

        assert_eq!(
            r.message_at(created),
            Some("Session folder created."),
            "should show immediately after creation"
        );
        assert_eq!(
            r.message_at(created + OPERATION_RESULT_TTL - Duration::from_secs(1)),
            Some("Session folder created."),
            "should still show just before the TTL elapses"
        );
        assert_eq!(
            r.message_at(created + OPERATION_RESULT_TTL),
            None,
            "should be gone the moment the TTL elapses"
        );
        assert_eq!(
            r.message_at(created + Duration::from_secs(4 * 86_400)),
            None,
            "must not resurface days later"
        );
    }

    #[test]
    fn durable_result_survives_indefinitely() {
        // A failed clone means the session has no workspace isolation — a
        // condition that stays true, so the warning must stay visible.
        let r = OperationResult::durable("Clone failed; session is running in the project source.");
        assert_eq!(r.expires_at, None);

        let now = SystemTime::now();
        for offset in [Duration::ZERO, Duration::from_secs(4 * 86_400)] {
            assert_eq!(
                r.message_at(now + offset),
                Some("Clone failed; session is running in the project source."),
            );
        }
    }

    #[test]
    fn session_hides_expired_result_and_keeps_durable_one() {
        // The Session-level accessor is what the sidebar renders through.
        let mut s = sample("s");
        assert_eq!(
            s.operation_result_message(),
            None,
            "no result → no subtitle"
        );

        s.operation_result = Some(OperationResult {
            message: "Session folder created.".into(),
            expires_at: Some(SystemTime::now() - Duration::from_secs(1)),
        });
        assert_eq!(
            s.operation_result_message(),
            None,
            "already-expired result must not render"
        );

        s.operation_result = Some(OperationResult::transient("Session folder created."));
        assert_eq!(
            s.operation_result_message(),
            Some("Session folder created."),
            "fresh confirmation renders"
        );

        s.operation_result = Some(OperationResult::durable("Clone failed."));
        assert_eq!(s.operation_result_message(), Some("Clone failed."));
    }

    // --- Active-runtime timer -------------------------------------------

    #[test]
    fn counts_toward_runtime_only_excludes_paused_and_done() {
        use super::SessionStatus::*;
        for s in [Running, Idle, AwaitingInput, ResponseReady] {
            assert!(s.counts_toward_runtime(), "{s:?} should count");
        }
        for s in [Suspended, Done] {
            assert!(!s.counts_toward_runtime(), "{s:?} should be frozen");
        }
    }

    #[test]
    fn paused_session_reports_only_banked_runtime() {
        use std::time::Duration;
        // Frozen session: active_since is None, so runtime == accumulator and
        // does not advance with wall-clock time.
        let mut s = sample("s");
        s.active_accumulated = Duration::from_secs(5 * 3600);
        assert_eq!(s.active_runtime(), Duration::from_secs(5 * 3600));
        assert_eq!(s.elapsed_display(), "5h 0m");
    }

    /// AC (DEV-1254): `turn` increments on entering Running from any state
    /// except AwaitingInput.
    #[test]
    fn turn_counts_entries_into_running_except_from_awaiting_input() {
        use super::SessionStatus as S;
        for from in [S::Idle, S::ResponseReady, S::Suspended, S::Done] {
            let mut s = sample("s");
            s.set_status(from);
            let before = s.turn;
            s.set_status(S::Running);
            assert_eq!(s.turn, before + 1, "from {from:?}");
        }

        let mut s = sample("s");
        s.set_status(S::Running);
        let turn = s.turn;
        s.set_status(S::AwaitingInput);
        s.set_status(S::Running);
        assert_eq!(s.turn, turn, "answering a prompt continues the turn");
        s.set_status(S::Running);
        assert_eq!(s.turn, turn, "Running to Running is not a new turn");
        s.set_status(S::ResponseReady);
        s.set_status(S::Running);
        assert_eq!(s.turn, turn + 1);
    }

    #[test]
    fn set_status_banks_in_flight_stretch_on_pause() {
        use super::SessionStatus;
        use std::time::Duration;
        let mut s = sample("s");
        // Simulate a live session that has been running for ~10s.
        s.set_status(SessionStatus::Running);
        s.active_since = Some(SystemTime::now() - Duration::from_secs(10));
        s.set_status(SessionStatus::Suspended);
        // Stretch is banked and the clock is stopped.
        assert!(s.active_since.is_none());
        assert!(s.active_accumulated >= Duration::from_secs(10));
    }

    #[test]
    fn set_status_resumes_clock_from_frozen() {
        use super::SessionStatus;
        use std::time::Duration;
        let mut s = sample("s");
        s.active_accumulated = Duration::from_secs(120);
        assert!(s.active_since.is_none());
        s.set_status(SessionStatus::Running);
        // Clock restarts; prior banked runtime is preserved.
        assert!(s.active_since.is_some());
        assert_eq!(s.active_accumulated, Duration::from_secs(120));
    }

    #[test]
    fn transition_within_live_states_does_not_rebank() {
        use super::SessionStatus;
        use std::time::Duration;
        let mut s = sample("s");
        s.set_status(SessionStatus::Running);
        let since = s.active_since;
        s.set_status(SessionStatus::AwaitingInput);
        // Both are counting states — the running stretch is untouched.
        assert_eq!(s.active_since, since);
        assert_eq!(s.active_accumulated, Duration::ZERO);
    }

    #[test]
    fn resolving_permission_prompt_resets_state_timestamp() {
        use super::SessionStatus;
        use std::time::Duration;
        let mut s = sample("s");
        s.set_status(SessionStatus::AwaitingInput);
        // Blocked for a minute before the user answered.
        s.status_since = SystemTime::now() - Duration::from_secs(60);
        let blocked_since = s.status_since;

        let before = SystemTime::now();
        s.resolve_permission_prompt(true);

        assert_eq!(s.status, SessionStatus::Running);
        assert!(s.attention_context.is_none());
        assert!(
            s.status_since >= before,
            "state age must restart at the approval, not at {blocked_since:?}"
        );
    }

    #[test]
    fn resolving_permission_prompt_keeps_runtime_counting() {
        use super::SessionStatus;
        use std::time::Duration;
        let mut s = sample("s");
        s.set_status(SessionStatus::AwaitingInput);
        s.active_since = Some(SystemTime::now() - Duration::from_secs(30));

        s.resolve_permission_prompt(true);

        assert!(
            s.active_since.is_some(),
            "runtime clock must be live after approve"
        );
        assert!(s.active_runtime() >= Duration::from_secs(30));
        assert_eq!(s.active_accumulated, Duration::ZERO, "no spurious bank");
    }

    /// A session blocked on a permission prompt, as the Notification hook
    /// leaves it: ⚠ with the prompt's context attached.
    fn blocked_on_permission() -> Session {
        let mut s = sample("s");
        s.set_status(SessionStatus::AwaitingInput);
        s.attention_context = Some(super::AttentionContext {
            kind: AttentionKind::Permission,
            tool_name: Some("Bash".into()),
            tool_input_summary: Some("rm -rf build".into()),
            message: Some("Claude needs your permission to use Bash".into()),
            request: None,
            menu: None,
            prompt_id: 1,
        });
        s
    }

    // DEV-1453: Deny used to mark the session Running for good. Claude Code
    // ends the turn on an Esc denial and fires no Stop hook, so the session
    // has to be put where a finished turn goes: waiting on you.
    #[test]
    fn deny_leaves_the_session_waiting_on_you() {
        let mut s = blocked_on_permission();
        s.resolve_permission_prompt(false);
        assert_eq!(s.status, SessionStatus::ResponseReady);
        assert!(s.attention_context.is_none(), "the question is gone");
    }

    #[test]
    fn allow_leaves_the_session_running() {
        let mut s = blocked_on_permission();
        s.resolve_permission_prompt(true);
        assert_eq!(s.status, SessionStatus::Running);
        assert!(s.attention_context.is_none());
    }

    #[test]
    fn deny_restarts_the_state_age_and_keeps_runtime_counting() {
        use std::time::Duration;
        let mut s = blocked_on_permission();
        s.status_since = SystemTime::now() - Duration::from_secs(60);
        s.active_since = Some(SystemTime::now() - Duration::from_secs(30));

        let before = SystemTime::now();
        s.resolve_permission_prompt(false);

        assert!(s.status_since >= before, "age restarts at the denial");
        assert!(s.active_since.is_some(), "an open session keeps counting");
        assert!(s.active_runtime() >= Duration::from_secs(30));
        assert_eq!(s.active_accumulated, Duration::ZERO, "no spurious bank");
    }

    #[test]
    fn deny_ends_the_turn_and_the_next_prompt_starts_a_new_one() {
        let mut s = blocked_on_permission();
        let turn = s.turn;
        s.resolve_permission_prompt(false);
        assert_eq!(s.turn, turn, "denying ends this turn, it starts no other");
        // You type what to do instead: UserPromptSubmit → Running.
        s.set_status(SessionStatus::Running);
        assert_eq!(s.turn, turn + 1);
    }

    #[test]
    fn allow_continues_the_turn_that_asked() {
        let mut s = blocked_on_permission();
        let turn = s.turn;
        s.resolve_permission_prompt(true);
        assert_eq!(s.turn, turn);
    }

    // What the rest of the app makes of each answer. The attention bar lists
    // only AwaitingInput; the quit banner counts every open session and the
    // quit record keeps working (mid-task) sessions apart from finished ones.
    #[test]
    fn after_deny_the_session_is_open_and_not_working() {
        let mut s = blocked_on_permission();
        s.resolve_permission_prompt(false);
        assert!(crate::reopen::counts_as_running(s.status), "quit banner");
        assert!(
            !crate::reopen::was_mid_task(s.status),
            "not working: it must not come back \"Interrupted by quit\""
        );
        assert_ne!(
            s.status,
            SessionStatus::AwaitingInput,
            "no Allow button for a prompt that is gone"
        );
        assert!(s.status.is_active(), "still a session you can type into");
    }

    #[test]
    fn after_allow_the_session_is_working() {
        let mut s = blocked_on_permission();
        s.resolve_permission_prompt(true);
        assert!(crate::reopen::counts_as_running(s.status));
        assert!(crate::reopen::was_mid_task(s.status));
    }

    #[test]
    fn elapsed_display_surfaces_days_past_24h() {
        use std::time::Duration;
        let mut s = sample("s");
        s.active_accumulated = Duration::from_secs(3 * 86_400 + 5 * 3600 + 42 * 60);
        assert_eq!(s.elapsed_display(), "3d 5h");
    }

    #[test]
    fn elapsed_display_sub_day_formats() {
        use std::time::Duration;
        let mut s = sample("s");
        s.active_accumulated = Duration::from_secs(45);
        assert_eq!(s.elapsed_display(), "45s");
        s.active_accumulated = Duration::from_secs(3 * 60 + 7);
        assert_eq!(s.elapsed_display(), "3m 7s");
        s.active_accumulated = Duration::from_secs(2 * 3600 + 13 * 60);
        assert_eq!(s.elapsed_display(), "2h 13m");
    }

    // ── AttentionKind classification (DEV-788) ───────────────────────
    //
    // Every case below is a shape observed in the real event log
    // (~3,300 notifications across 156 session logs, 29 September 2026),
    // not an invented one. The counts in the comments are the observed
    // frequencies, so a future reader can tell a load-bearing case from a
    // long-tail one.

    use super::{classify_attention, AttentionKind};

    #[test]
    fn idle_nudge_with_empty_cache_is_idle() {
        // 2,858 occurrences — by far the commonest notification there is.
        assert_eq!(
            classify_attention(None, Some("Claude is waiting for your input")),
            AttentionKind::Idle
        );
    }

    #[test]
    fn idle_nudge_beats_a_stale_tool_cache() {
        // 2 occurrences: a `PostToolUse` that never landed left `Bash` cached
        // when the idle nudge arrived. Structure-first would call this a
        // permission prompt; the message is right and must win.
        assert_eq!(
            classify_attention(Some("Bash"), Some("Claude is waiting for your input")),
            AttentionKind::Idle
        );
    }

    #[test]
    fn permission_prompt_with_cached_tool_is_permission() {
        // 159 Bash + 130 MCP tools + a handful of Write/Edit.
        assert_eq!(
            classify_attention(Some("Bash"), Some("Claude needs your permission")),
            AttentionKind::Permission
        );
        assert_eq!(
            classify_attention(
                Some("mcp__linear-mcp__linear_graphql"),
                Some("Claude needs your permission")
            ),
            AttentionKind::Permission
        );
    }

    #[test]
    fn permission_prompt_survives_an_empty_cache() {
        // 3 occurrences — the notification arrived without a PreToolUse we saw.
        assert_eq!(
            classify_attention(None, Some("Claude needs your permission")),
            AttentionKind::Permission
        );
    }

    #[test]
    fn question_tools_are_questions_despite_permission_copy() {
        // 49 occurrences. This is the whole reason the kind exists: Claude Code
        // announces `AskUserQuestion` as a permission request, so the message
        // cannot separate it, and Enter here picks a highlighted option rather
        // than granting anything.
        assert_eq!(
            classify_attention(
                Some("AskUserQuestion"),
                Some("Claude needs your permission")
            ),
            AttentionKind::Question
        );
        assert_eq!(
            classify_attention(Some("ExitPlanMode"), Some("Claude needs your permission")),
            AttentionKind::Question
        );
    }

    #[test]
    fn absent_message_falls_back_to_the_cache() {
        // 107 notifications carried no message at all: 88 with an empty cache
        // (idle) and 19 with a tool still cached (blocked on it).
        assert_eq!(classify_attention(None, None), AttentionKind::Idle);
        assert_eq!(
            classify_attention(Some("Bash"), None),
            AttentionKind::Permission
        );
    }

    #[test]
    fn reworded_permission_copy_still_classifies_structurally() {
        // The fragility guard. If Claude Code renames its notification copy,
        // an unrecognised message must fall through to the cache rather than
        // silently reclassifying every permission prompt as idle.
        assert_eq!(
            classify_attention(Some("Bash"), Some("Claude would like to run a command")),
            AttentionKind::Permission
        );
    }

    #[test]
    fn third_party_notifications_do_not_read_as_blocked() {
        // Observed: a TTS plugin and a review bot both emit `Notification`
        // events with their own copy. Before DEV-788 these flipped the session
        // to a peach triangle; nothing about them is blocking.
        for msg in [
            "Compare Oven Timers finished",
            "Session paused",
            "Claude Code login successful",
        ] {
            assert_eq!(
                classify_attention(None, Some(msg)),
                AttentionKind::Idle,
                "{msg}"
            );
        }
    }

    #[test]
    fn informative_message_drops_claude_codes_own_copy() {
        use super::AttentionContext;
        let ctx = |m: Option<&str>| AttentionContext {
            kind: AttentionKind::Idle,
            tool_name: None,
            tool_input_summary: None,
            message: m.map(str::to_string),
            request: None,
            menu: None,
            prompt_id: 1,
        };
        assert_eq!(
            ctx(Some("Claude is waiting for your input")).informative_message(),
            None
        );
        assert_eq!(
            ctx(Some("Claude needs your permission")).informative_message(),
            None
        );
        assert_eq!(ctx(None).informative_message(), None);
        assert_eq!(ctx(Some("   ")).informative_message(), None);
        // Third-party hook output is the only place this text is ever shown.
        assert_eq!(
            ctx(Some("Compare Oven Timers finished")).informative_message(),
            Some("Compare Oven Timers finished")
        );
    }

    #[test]
    fn only_idle_is_non_blocking() {
        assert!(AttentionKind::Permission.is_blocking());
        assert!(AttentionKind::Question.is_blocking());
        assert!(!AttentionKind::Idle.is_blocking());
    }

    #[test]
    fn every_kind_has_its_own_shape() {
        // The accessibility contract: colour is not the differentiator.
        let shapes = [
            AttentionKind::Permission.icon_name(),
            AttentionKind::Question.icon_name(),
            AttentionKind::Idle.icon_name(),
        ];
        let mut unique = shapes.to_vec();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), shapes.len(), "two kinds share an icon");
    }
}
