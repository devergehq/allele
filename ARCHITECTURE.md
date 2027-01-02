# Allele architecture

> **Status: Applied.**
>
> This document describes the architecture of Allele — the patterns, module layout,
> invariants, and extension recipes the codebase implements. It was originally authored
> during the 2026-04-19 decomposition session
> (see [`docs/session-2026-04-19.md`](docs/session-2026-04-19.md)), re-harvested against
> current master when that branch diverged too far to merge cleanly, and then re-applied
> via the 19-phase playbook tracked in [`docs/RE-DECOMPOSITION-PLAN.md`](docs/RE-DECOMPOSITION-PLAN.md).
>
> The six patterns in §3, the module layout in §2, and the invariants in §4 all
> correspond to code that is live on the branch. Phase-by-phase adoption progress
> is in §3.6 (for typed errors) and in the plan doc.
>
> For system-level / tech-stack architecture (GPUI vs alternatives, PTY flow,
> process model, vendor decisions), see [`docs/architecture.md`](docs/architecture.md).
> That doc answers *"why this stack?"*; this one answers *"why these modules, these
> patterns, these invariants?"*

_Audience: future contributors and AI agents editing this codebase._

This document captures **why** the code is shaped the way it is. When you
read the source and something seems odd, check here first — most
apparent oddities are deliberate responses to a real constraint.

---

## 1. The problem Allele solves

Allele is a native macOS desktop app for running multiple **Claude Code
sessions** in parallel, each in its own **copy-on-write clone** of a
project directory. A user can spawn five concurrent variants of the
same task without conflicting working trees.

The core primitives:

- **APFS `clonefile(2)`** — near-instant, zero-disk-cost snapshots of a
  directory. One project × N sessions means N clones; thanks to COW, N
  × 0 disk cost until files are modified.
- **PTYs** — each session runs `claude --session-id <uuid>` (or a shell)
  in its own pseudoterminal, rendered inside a GPUI terminal widget.
- **Git archive refs** — when a session closes, its branch is archived
  under `refs/allele/archive/<id>` on canonical so work is never lost
  and can be restored into a new session.
- **Hook events** — Claude Code's hook system writes JSONL files to
  `<root>/.allele/events/`. Allele polls them to update session status
  (Running / AwaitingInput / ResponseReady / Done). The directory is
  substituted into the receiver script at install time, so a redirected
  instance's sessions report to *that* instance (DEV-951).

Everything else in the codebase exists to make those four things
ergonomic.

---

## 2. Module layout

```
src/
├── main.rs                 # entry point, AppState constructor, Render impl,
│                           # panic hook, macOS app menu, About panel
├── app_state.rs            # AppState struct + 5 cohesive sub-structs (one per window)
├── app_services.rs         # AppServices: what there is one of per process (§4.11)
├── open_windows.rs         # registry of open workspace windows, most recent first
├── open_workspace.rs       # the workspace a window shows; workspace.toml read/write
├── welcome.rs              # the welcome window: open, new, Recent, Quit
├── workspace_ui/           # header menu, Open/New workspace, Add project, close & quit (DEV-1507)
├── actions.rs              # PendingAction + 8 family enums (command pattern)
├── errors.rs               # AlleleError + Result<T> alias
├── commands.rs             # the named command table: keymap, palette, menus
├── shell_env.rs            # login shell's environment + env_files, loaded once at launch
├── keymap.rs               # table defaults + ~/.allele/keymap.json overrides
├── agent_guide.rs          # generated ~/.allele/AGENTS.md, written at launch
│
├── dispatch/               # agent session dispatch over a control socket
│   ├── mod.rs              # off-thread → foreground-with-Window primitive
│   ├── protocol.rs         # wire types (deliberately not the internal ones)
│   ├── server.rs           # ~/.allele/control.sock, 0600
│   ├── handler.rs          # read-only ops, non-interactive by contract
│   ├── create.rs           # sessions.create — the only async operation
│   ├── admission.rs        # dispatched-session cap + depth limit (§4.8)
│   ├── address.rs          # durable session addresses (never name-derived)
│   ├── ext.rs              # allele.ext/1: hello, capabilities, subscribe (§4.10)
│   ├── hub.rs              # ext/1 stream fan-out: diff, seq, bounded queues
│   └── mcp.rs              # `Allele --mcp-serve` stdio MCP server
├── repositories.rs         # SettingsRepository + StateRepository traits
│
├── platform/               # OS-abstraction layer
│   ├── mod.rs              # 3 traits + Platform bundle + global() accessor
│   ├── apple.rs            # macOS impls (clonefile, AppleScript, open/afplay)
│   └── unsupported.rs      # Linux/Windows fallbacks
│
├── pending_actions.rs      # dispatch_pending_action + 8 family handlers
├── session_ops.rs          # add/resume/close/remove/navigate session + config
├── hook_events.rs          # apply_hook_event + trigger_auto_naming
├── project_adds/           # adding a project because a paired Mac asked (DEV-2030)
├── ready/                  # a project's own check whether this Mac can work on it (DEV-2031)
├── runner/                 # can this Mac take a session, how busy is it (DEV-1778), and an agent's way to a paired Mac (DEV-2193)
├── remote/                 # multi-machine transport (DEV-1159)
│   ├── identity.rs         # per-data-root secret key (Keychain) + machine name
│   ├── transport.rs        # PeerTransport / PeerConnection seam, PeerId, config
│   ├── link.rs             # PeerLink: heartbeat-driven close-stale-then-redial
│   └── iroh_transport.rs   # the iroh adapter — the only file naming `iroh`
├── reader.rs               # Reader tab (read-only file tree, preview, context menu)
├── sidebar/                # render.rs builds the list; sessions on paired Macs (DEV-2029):
│   ├── placement.rs        #   which project here each one belongs to
│   ├── row_order.rs        #   the saved order of a project's mixed rows
│   └── remote_rows.rs      #   their rows and tags, and the MACHINES section
├── drawer/mod.rs           # render_drawer + drawer tab helpers
│
├── agents/                 # AgentAdapter trait + Claude/Opencode/Generic impls
├── browser/                # macOS-only Chrome AppleScript driver
├── clone/                  # Workspace clone + trash + orphan sweep
├── config/                 # allele.json (per-project config) parser
├── git/                    # git subprocess wrapper (pull, branch, archive)
├── hooks/                  # Hook receiver install + event watcher + dialogs
├── project/                # Project struct (source path, sessions, archives)
├── scratch_pad/            # Compose overlay entity + clipboard image helper
├── session/                # Session + DrawerTab + status machine
├── settings/               # Settings data model + JSON IO
├── settings_window.rs      # GPUI Settings window entity
├── state/                  # PersistedState (state.json) + archived sessions
├── terminal/               # PTY + GPUI terminal grid element
├── text_input/             # Reusable focus-aware text input
├── trust/                  # Claude Code trust file updater
└── workspace/              # workspace.toml model + Allele → workspace → project resolution
```

---

## 3. Patterns — what they are, why they're here

Six patterns carry most of the design weight. They aren't gratuitous;
each one solves a concrete problem that biting us pre-refactor.

### 3.1 Command pattern — `PendingAction`

**Problem**: GPUI mouse/keyboard listeners borrow the render tree while
they run. A listener cannot mutate `AppState` directly because the
tree is immutable during paint. Inline mutation leads to
"ArenaRef-after-arena-cleared" crashes (documented in
`main.rs` pending-action dispatch comments).

**Solution**: listeners enqueue `PendingAction` values into
`AppState.pending_action`. The next render tick drains the queue
*before* building the tree.

**Type shape** (see `actions.rs`):

```rust
enum PendingAction {
    Session(SessionAction),
    Archive(ArchiveAction),
    Drawer(DrawerAction),
    Sidebar(SidebarAction),
    Project(ProjectAction),
    Settings(SettingsAction),
    Browser(BrowserAction),
    Overlay(OverlayAction),
}
```

Each family enum holds its own variants. `From<FamilyAction>` impls
let call sites write `SessionAction::CloseActive.into()` rather than
`PendingAction::Session(SessionAction::CloseActive)`.

**Dispatch** (see `pending_actions.rs`): `dispatch_pending_action` is
an 8-arm top-level match that delegates to `handle_<family>_action`
methods. Each handler only knows its own sub-enum.

**Extending it**: to add a new action,
1. add a variant to the appropriate family enum in `actions.rs`
2. add a match arm in the matching `handle_*_action` method in
   `pending_actions.rs`
3. call sites use `FamilyAction::NewVariant.into()`

Do not add a new family unless the action genuinely doesn't belong in
any existing one — the family list is stable by design.

### 3.2 Adapter pattern — `platform::*`

**Problem**: Allele is deeply macOS-coupled (APFS clonefile, AppleScript
for Chrome, `open(1)`, `afplay`, Cocoa dialogs). Scattering
`#[cfg(target_os = "macos")]` through business logic made porting
infeasible.

**Solution**: four traits in `platform/mod.rs` carve the OS boundary:

- **`CloneBackend`** — copy-on-write cloning. `clone(src, dst)`,
  `supports_cow()`, `name()`. macOS uses `libc::clonefile`; non-macOS
  fallback does a recursive `std::fs::copy`.
- **`BrowserIntegration`** — Chrome tab control. `is_running`,
  `create_tab`, `activate_tab`, `navigate_tab`, `close_tab`. macOS
  drives Chrome via AppleScript. Non-macOS returns `false` / `None`
  everywhere — callers fall back to `SystemShell::open_url`.
- **`SystemShell`** — miscellaneous OS primitives: `open_url`,
  `reveal_in_files`, `play_sound`, `show_fatal_dialog`, `computer_name`.
  macOS wraps `open`, `afplay` (one at a time), `NSAlert`, `scutil`. Non-macOS uses
  `xdg-open`/`explorer` with logged stubs for sound/dialog.
- **`SecretStore`** — small secrets by `(service, account)`: `load`,
  `store`. macOS is the login Keychain. Non-macOS **refuses** with
  `PlatformUnsupported` — it never falls back to a file (DEV-1159).

**Bundle**: `Platform` holds all four behind `Arc<dyn Trait>` so
background tasks get cheap clones.

**Selection**: `Platform::detect()` picks per `#[cfg(target_os)]` at
startup, exactly once. Stored on `AppState` AND in a process-wide
`OnceLock` accessor `platform::global()` so leaf components like
`TerminalView` (deeply nested GPUI entities) can reach it without
explicit injection.

**Why a singleton escape hatch?** Dependency injection all the way
down would require threading `Arc<dyn SystemShell>` through every
GPUI entity's constructor. For leaves that use the shell in one
place (URL-click handler), `platform::global()` is pragmatic. This
is the only approved use of the global — handlers on `AppState` must
use `self.platform`.

**Extending it**: adding a new platform op → add method to the
appropriate trait, implement in both `apple.rs` and
`unsupported.rs`. If the op is genuinely unsupportable on non-macOS,
log via `tracing::warn!` in the stub rather than silently no-op'ing
— missing functionality should be discoverable.

### 3.3 Repository pattern — `repositories::*`

**Problem**: `Settings::load()` / `save()` were inherent methods on
the data type, mixing schema with IO. Unit-testing state transitions
required filesystem setup / teardown. There was no way to spin up
an `AppState` in a test.

**Solution**: two traits in `repositories.rs`:

```rust
trait SettingsRepository: Send + Sync {
    fn load(&self) -> Settings;
    fn save(&self, settings: &Settings) -> Result<(), AlleleError>;
}
trait StateRepository: Send + Sync {
    fn load(&self) -> PersistedState;
    fn save(&self, state: &PersistedState) -> Result<(), AlleleError>;
}
```

**Production**: `JsonFileSettingsRepo` / `JsonFileStateRepo` delegate
to the existing inherent `Settings::{load,save}` methods so the seed
logic + atomic-write semantics stay in one place.

**Tests**: `InMemorySettingsRepository` / `InMemoryStateRepository`
in `repositories::fakes` (gated `#[cfg(test)]`, crate-visible so any
module can reach them) provide deterministic fakes — tests set initial
state, run handlers, assert on the saved state. `app_state::fixture`
bundles them into a drivable `AppState`; see §5.6.

**Injection**: `Repositories` bundle lives on `AppState.repos`,
Arc-cloned into background tasks. `AppState::save_state` /
`save_settings` go through `self.repos.*` rather than calling data
types' inherent methods.

**Extending it**: adding a new persisted file → define trait with
`load` / `save` methods, add JSON-file + in-memory impls, include in
the `Repositories` bundle, inject into `AppState`.

### 3.4 Dirty-flag persistence coordinator

**Problem**: pre-refactor there were 22 `save_state()` + 15
`save_settings()` calls scattered across handlers. Easy to forget one
on a new feature; each mutation redundantly re-serialised and
re-wrote the whole file.

**Solution**: `AppState` carries two `bool` flags:

- `state_dirty`
- `settings_dirty`

A third, `decisions.dirty` (set by `mark_decisions_dirty()`), covers
`decisions.json` — the decision list (DEV-1267), behind
`repositories::DecisionsRepository` and flushed by the same checkpoint
and debounce.

Handlers call `self.mark_state_dirty()` / `self.mark_settings_dirty()`
after mutating state. The render method's final act is
`self.checkpoint_persistence()` which drains the flags, writing at
most once per file per frame (N mutations per frame coalesce to one
write).

**Where the flush happens**: very bottom of `fn render(...)` in
`main.rs`. Search for `checkpoint_persistence()` — it's the single
exit point.

**Invariant**: handlers that mutate persisted state MUST call
`mark_*_dirty()`. If they forget, the mutation is kept in memory but
never written — the next startup will load stale state. This is the
safe degenerate case (no crash, no data loss pre-restart) but still
a bug.

**Why not auto-dirty every mutation?** Rust doesn't give us a hook
into field assignment, and wrapping every field in an interior-mutable
"tracked" type would pollute the struct surface. Explicit marking is
the simplest thing that works.

### 3.5 Sub-struct composition — `AppState.*`

**Problem**: pre-refactor `AppState` had 30 flat fields across 6 impl
blocks. Field accesses like `self.sidebar_width`, `self.drawer_height`,
`self.confirming_quit` gave no hint which subsystem owned them, and
code touching one subsystem had broad read/write access to all others.

**Solution**: 5 sub-structs bundle cohesive fields (see `app_state.rs`):

- `SidebarState` — `visible`, `width`, `resizing`
- `RightPanelState` — same shape, separate type so they can diverge
- `DrawerState` — `height`, `resizing`, `rename`, `rename_focus`
- `ReaderState` — `selected_path`, `expanded_dirs`, `preview`,
  `context_menu`
- `ConfirmationState` — `discard`, `dirty_session`, `quit`

Accesses become `self.sidebar.width`, `self.drawer.rename`, etc.

**Where this unlocks real wins**: a method that only needs drawer
state could take `&mut DrawerState` rather than `&mut AppState`,
reducing what it can inadvertently touch. As of writing this hasn't
been done — methods still take `&mut self` — but the option is on
the table now.

**Not refactored into sub-structs**: `user_settings`, `platform`,
`repos`, `hooks_settings_path`, `main_tab`, `scratch_pad*`,
`browser_status`, `settings_window`, `pull_warning`,
`editing_project_settings`. These are either single-field or
genuinely cross-cutting (platform, repos). Don't pack unrelated
fields into a sub-struct just for symmetry.

### 3.6 Typed errors — `errors::AlleleError`

**Problem**: pre-refactor, every fallible operation used
`anyhow::Result`. Errors crossed boundaries as `format!("{e}")`
strings; no caller could branch on failure mode. `eprintln!` was
used for both diagnostics and errors.

**Solution**: `thiserror`-backed `AlleleError` enum (see `errors.rs`)
with variants for the real failure categories: `Io`, `Json`, `Git`,
`Clone`, `Agent`, `Config`, `State`, `PlatformUnsupported`, `Other`.

**Adoption status** (as of the re-decomposition phase 17 landing):
- ✅ `clone::*` — all 6 public fns (`create_session_clone`, `create_clone`,
  `delete_clone`, `trash_base`, `trash_clone`, `trash_orphans`)
- ✅ `git::*` public fns — 10 of them (`pull`, `git_init`, `create_session_branch`,
  `fetch_session_branch`, `auto_commit_if_dirty`, `archive_session`,
  `delete_ref`, `list_archive_refs`,
  `rename_session_branch`, `rename_current_branch`)
- ⏳ `git::run_git` / `run_git_stdout` internal helpers remain on
  `anyhow::Result` — bridged at each public call site via
  `.map_err(|e| AlleleError::Git(e.to_string()))`. These stay on anyhow by
  design; they're implementation detail, not boundary API.
- ⏳ `config`, `agents`, `hooks` still on `anyhow::Result` — deferred to a
  follow-up commit.

Migration strategy: convert one boundary function at a time. When
bridging to an `anyhow` internal helper, use
`.map_err(|e| AlleleError::Git(e.to_string()))` at the bridge point.

**Logging**: `tracing::{info, warn, error}` replaces `eprintln!`.
- `info!` for startup / state-transition diagnostics
- `warn!` for recoverable failures ("continuing")
- `error!` for fatal errors / crash handler
- Filter via `ALLELE_LOG` env var (default `info`)

---

## 4. Key invariants

Things that must stay true. Violating these breaks the app in
non-obvious ways.

### 4.1 Platform singleton is set exactly once, before any window opens

`Platform::detect().install_global()` in `main()` MUST complete before
any GPUI entity constructor runs. `platform::global()` panics if
called before `install_global`. This is a real invariant violation —
don't quiet the panic.

### 4.2 Pending actions flush at render time, not at enqueue time

Listeners set `self.pending_action = Some(X.into())`. Nothing
processes it until the next render tick. Between enqueue and dispatch,
the action is queued on `AppState` — don't read `pending_action`
assuming fresh state.

### 4.3 `skip_refocus` suppresses terminal refocus

Most handlers should return focus to the active terminal after
running (keyboard input goes back to Claude). Drawer / settings /
overlay actions manage focus themselves — they set
`*skip_refocus = true` in the per-family handler so the top-level
dispatcher's post-action block is skipped.

### 4.4 `save_state` / `save_settings` are private to AppState

Direct calls happen only inside `checkpoint_persistence()`. External
handlers MUST use `mark_*_dirty()` — bypassing the checkpoint means
(a) losing coalescing, (b) writing mid-mutation so a concurrent read
could see torn state, (c) being a hidden IO cost in a hot path.

Two blocking writes exist besides the coordinator, both because the
process may not survive the debounce: the quit path
(`flush_persistence_blocking`), and the reopen guard
(`AppState::drive_reopen`, DEV-1449), which must be on disk before the
first session starts reopening so that a crash during the reopen is
recognised on the next launch. On a launch that reopens nothing, the
same method clears the last run's quit record and guard the same way.
Either runs at most once per launch or reopen, never per frame.

### 4.5 GPUI entities are dropped to release resources

`Session.terminal_view = None` is not just a UI cleanup — dropping
the `Entity<TerminalView>` fires `PtyTerminal::Drop` which sends
`Msg::Shutdown` to the PTY's worker thread, killing the child
process. Any refactor that keeps entity handles alive needs to
consider whether PTYs are also leaking.

### 4.6 Session IDs are shared with Claude Code

A session's `id` is a UUID that is passed to claude via
`--session-id`. Claude writes its history JSONL under
`~/.claude/projects/<slug>/<id>.jsonl`. Session identity must survive
rename (e.g. auto-naming updates labels but never IDs).

### 4.7 Session folders live under `~/.allele/sessions/<project>/<short-id>/`

A session's clone is its **session folder**. `short-id` is the first 8
chars of the session UUID. Collisions are astronomically rare; when
detected, a `-alt` suffix is appended. Never treat clone paths as stable
outside this layout. `paths::sessions_root()` is the only source of the
root.

Until DEV-1504 the root was `~/.allele/workspaces/`, which now belongs to
workspaces. `clone::migrate` empties it on launch: each session folder, its
`~/.claude/projects/<dashed-path>/` conversation folder and its
`~/.claude.json` entry move together, every step idempotent, and the state
file holding the session (`state.json` or `state/<folder>.json`) is saved last
so an interrupted move replays. Nothing may
create a clone under the old root.

### 4.8 Dispatch admission: depth before capacity, both from settings

`dispatch::admission::admit` is the gate on `sessions.create` (a handover, below, has its
own), and it checks two independent limits (DEV-415):

- **Depth** — how deep dispatch may nest. A human's session is depth 0,
  what it dispatches is depth 1, and so on. Default **1**: a human's
  session may dispatch, its workers may not.
- **Cap** — dispatched sessions that exist at once, counted globally across
  every dispatcher and depth. Default **20**. Human-started sessions are
  never counted, and neither is what they hand over to.

Both are configurable in `settings.json` (DEV-600), for machines whose owner
runs orchestrators that need workers to dispatch a helper of their own:

```json
"dispatch": { "max_depth": 2, "max_sessions": 30 }
```

Either key may be omitted and keeps its default; `max_depth: 0` turns
dispatch off. Settings are read at startup, so a change needs a relaunch —
and since allele rewrites the whole file on save, edit it while allele is
quit. There is deliberately no settings-window control.

What must stay true whatever the configuration:

- **A child's depth is derived from allele's record of its creator,** never
  from the request. `CreateRequest` carries no depth and no limit fields.
- **Depth is checked before capacity,** so a recursion attempt is reported as
  recursion rather than as "capacity", which would invite a retry that can
  never succeed.
- **Depth arithmetic cannot wrap or saturate** (`checked_add`), so even
  `max_depth: 255` ends.
- **The defaults stay 1 and 20.** Raising depth is an opt-in, never a
  default: every dispatched session runs the same "dispatch when
  parallelisable" rule, so each allowed level multiplies the fleet.

These bound *dispatch* recursion by an agent following its own rules. They
are not a security control — a session with a shell can reach processes and
files allele cannot see; see DEV-419.

**A handover replaces a session, so it starts at depth 0** (`sessions_hand_over`, DEV-2171,
`dispatch::handover`). The new session is the user's own: `SessionOrigin::Human`, its prompt as
it was written, nobody to report to. `admit` doesn't see it. What must stay true instead, or a
chain of handovers could branch:

- **At most one successor, and then no more sessions.** Every way to start one asks
  `handover::handed_over` first: a create here, a create for another Mac (also just before it is
  sent), a second handover. A new way has to ask too.
- **An unknown or ambiguous caller is refused.** A create takes an unknown caller for the
  user's; a handover may not.
- **The claim is made in the same foreground step as the check**, across every window, and is
  released when the new session doesn't start. It is saved only once that session exists.
- **Both ends record it** (`Session::handover`), and either is enough to refuse. The record goes
  along into the archive and into a sync bundle. A workspace that opens takes over what its file
  missed (`handover::recall`).
- **It is not a kind of `SessionOrigin`.** An older Allele that met an unknown kind couldn't read
  `state.json`, and would start without sessions.
- **The place in the cap goes along.** A session whose predecessor counted towards
  `max_sessions` counts too. Otherwise a helper could hand over and be discarded, again and
  again, and leave a session behind each time that counts nowhere. The handover itself isn't
  refused by a full cap, only by `max_depth: 0`, which turns off every start by an agent.
- **It stays on this Mac**, and a paired Mac can't ask for one.

**A paired Mac acts as its user when they click, and as an agent only when an
agent asks** (DEV-1194). The Allele that sends a request says which, in the frame
around it (`by` in `remote::wire::Frame::Request`), never inside the request, so
nothing on `control.sock` can claim to be a person.

| `by` | Needs | New session | Interrupt and discard | Suspend and resume (DEV-2205) |
|---|---|---|---|---|
| `person` | `control` | An ordinary one: no "dispatched by", nothing added to the prompt, outside depth and cap | Every session | Every session |
| `agent` | `control` and `agents` | Dispatched, at the depth of a caller Allele doesn't know, and counted in this Mac's cap | Only sessions that agents started | Never |
| left out (an older Allele) | `control` | As for an agent | As for an agent | Never |

- `agents` is on until someone turns it off for that Mac in Settings → Machines, also
  for a Mac paired before it existed (`remote::peers::AGENTS_BY_DEFAULT`). It never gives
  more than the pairing does: without `control` it counts for nothing.
- **A Mac says beforehand whether it would take a session** (`runner_offer`, DEV-1778),
  with the checks a create makes (`dispatch::create::room`, `agent_set_up`) and how busy
  it is. That reserves nothing: the create is checked again. An older Allele answers
  `bad_request`, which is how another Mac knows that it can't tell an agent from a person.
- An agent may send a prompt to any session, whoever started it, as on this Mac
  (`sessions_prompt`). The receiving Mac writes into its first line which Mac it came
  from, with its own name for that Mac (`stream::on_paired_mac`).
- **One way leads from an agent here to a paired Mac** (DEV-2193): `runner::route`, which
  only the drain may take, and only for a request made on this Mac. So nothing is passed on
  to a third one. Where a request was made comes from the side that received it
  (`dispatch::server::Origin`), because an older Allele doesn't say who asked. A Mac that
  doesn't answer is `machine_unreachable`, and a session that its Mac listed and no longer
  does is `session_not_listed`: archived or moved there, or in a window that was closed.
  Neither is ever `session_not_found`, or a dispatcher would start a second worker. What
  was listed is remembered until this Allele restarts.
- **An agent may name the Mac for a new session** (`machine`, DEV-2199, `runner::start`).
  That Mac is asked for an offer first, for the project's id there and its refusal, and then
  once to start it. A create without an answer may have worked, so it is never sent again, and
  a failed one never moves to another Mac. What was started where is kept in `placed.json`,
  so that such a session isn't `session_not_found` after a restart either.
- **Or Allele chooses it** (`auto`, DEV-2200, `runner::auto`). Every Mac is asked for an offer
  at once. One that refuses or has no room is left out, and a missing measurement only puts a
  Mac further back. The least busy processor wins, not the lowest load, because load counts
  programs that wait for the disk. What is on its way to a Mac counts too, so a burst spreads
  out. The ready check runs on the winner only, if the last one is over an hour old. After
  that it is as if the agent had named the Mac.
- **A create carries who started whom** (`SessionOrigin::Dispatched::chain`). The receiving
  Mac writes its own name for the sender's Mac into it (`session::chain_from`). It is shown
  and logged; the limits count on each Mac by itself.
- An agent there can't add a project, whatever the grant (§7.9).
- `control.sock` can't suspend or resume a session either. Resuming asks nothing on this
  Mac: a session that would need an answer here stays suspended, and the other Mac says why.
- A person's session is parked in `pending_dispatch_origins` as `Human`. That
  keeps the keyboard and the selection of whoever is at this Mac where they are.
- A paired Mac's agent is refused at once while macOS stands still. An agent here
  waits (DEV-2077).
- A person's create is answered once the session exists. Enter is never sent again to
  confirm the prompt, because the person has the session open.

### 4.9 `cx.notify()` can flush the dirty flags before you read them

A handler that calls `cx.notify()` schedules a redraw, and `Render::render`
ends in `checkpoint_persistence()`. So the sequence is:

```
handler mutates + mark_settings_dirty()  →  cx.notify()
   →  next frame renders  →  checkpoint_persistence()  →  flags drained, file written
```

The consequence, and the reason this is written down: **by the time control
returns to whatever called the handler, the flags may already be `false` and
the write already done.** A handler that does *not* notify leaves them set
until the next render.

This is the coordinator working as designed — not a bug — but it makes
"did this handler mark dirty?" unanswerable after the fact. Tests must
capture the flags in the same update block as the dispatch;
`fixture::Fixture::dispatch` returns them for exactly this reason (§5.6).
It cost an afternoon once (DEV-518); it should not cost a second one.

---

### 4.10 `allele.ext/1`: the contract is a crate, and the legacy tier is frozen

The wire types an extension may rely on live in `crates/allele-contract`, with
golden JSON fixtures that must round-trip (DEV-1254). `state.json` and
`events/*.jsonl` are private; nothing outside Allele should read them.

- **A connection is legacy until it says `hello`.** `server::serve` parses
  every other first line exactly as before, so a client with no `hello` gets
  byte-identical replies, parse errors included
  (`a_client_without_hello_gets_the_legacy_bytes` pins them). This is why the
  ext ops are not variants of `protocol::Request`: one more variant changes the
  "expected one of" text in every legacy parse error.
- **`hello` says what a prompt is checked for (DEV-1805).** Its answer carries
  `prompt_guards`, today `["unsent_text"]`: `sessions_prompt` refuses while a
  session holds text its user has not sent. An older Allele leaves the field
  out, so a client can hold its prompts back from one. Never remove a name, or
  change what it means, while its check is missing.
- **The stream diffs, it is not told.** The foreground hands `dispatch::hub` a
  complete view, and the hub diffs it against the last one, so no status path
  has to remember to announce itself. A view is only built while someone is
  subscribed (at most every 200 ms) or waiting on a query. `turn` is counted in
  `Session::set_status`, because a diff cannot see a turn that started and
  finished between two looks.
- **The foreground never waits on a client.** Each subscriber has a bounded
  queue fed with `try_send`. A full queue drops the subscriber with `lagged`.
  Socket writes happen on the connection's own thread, under a write timeout.
- **Capabilities contain accidents and are not security.** Until manifests
  exist, every client is granted `observe` and `prompt` at most, and
  `allele-mcp` is also granted `dispatch`.
- **`sessions_prompt` types; it never answers (DEV-1382).** It reaches any
  session, whoever started it (DEV-1805); interrupt and discard still refuse
  one a person started. It is a legacy op as well, gated on ext/1 by `prompt`.
  `dispatch::manage::gate` decides before anything is written, reading the
  catch-up strip's `wants_from_session`. It
  refuses with `session_busy` only what clears by itself: a running session
  (but see the next point),
  one not yet heard from within the boot budget, or one typed into within the
  confirmation window (`decisions.last_sent`, shared with the decision sweep,
  which holds the idle nudge after any send). Every `awaiting_input`, and the
  same two holds past their windows, are `session_awaiting_person`; no
  process or no bracketed paste is `session_not_live`. Delivery is `pty::deliver` with no Enter
  retries, because a retry that lands after the turn starts could grant the
  permission prompt the turn raised.
- **A working session queues what a person or another session sends.** Claude
  Code keeps what is typed while it works, so `gate` lets it in for the senders
  that `dispatch::manage::may_queue` names: you (DEV-2016), and a session on this
  Mac or a paired one (DEV-2335). `dispatch::queued` reads in the transcript that
  it was queued, and that confirms it. The Floor, other programs and Allele's own
  carry-on still get `session_busy`.
- **A person's unsent text is read off the screen (DEV-1805).** Keystrokes do
  not show that a draft was deleted, so `terminal::input_box` finds Claude
  Code's box between its two rules: undimmed text or shell mode is a draft
  (`session_busy`), and an empty box without the cursor means a menu or dialog
  has the keyboard (`session_awaiting_person`), including the ones no hook
  reports. A long draft scrolls inside the box, whose upper rule then reads
  `↑ 5 more`; without Claude Code's fullscreen setting it can push that rule
  off the screen instead. A Claude session with no box on screen takes nothing
  (`session_busy`), because a permission prompt is drawn in its place before
  its hook is read. If a later Claude Code draws the box differently, that
  refuses every prompt, and the log says `finds no Claude Code input box`.
  Another agent's box is never recognised: there, anything typed counts as
  unsent until an Enter is followed at once by a new turn. `PtyTerminal::write_typed`
  records typing, from this Mac and from a paired one; a new way for a person
  to type must use it.
- **An interrupt that nothing reports is read off the screen too (DEV-1851).**
  Escape before Claude has shown any answer puts the prompt back in the box,
  with no hook and no transcript line. `terminal::put_back` hears of all input
  (`PtyTerminal::write` and the mirror's), notes each Escape that goes into an
  empty box, and `interrupted::poll_once` ends the turn once text that nobody
  typed has stood there for half a second. A draft without a spinner proves
  nothing: a streaming answer looks the same. The screen can also lag behind
  the keys, so an Escape counts only once Claude has drawn something well after
  the input before it. In doubt the session stays `running`.
- **What Allele types by itself waits for an empty box too (DEV-1851).** A held
  answer and Away's command go in once a session is idle, and ask
  `dispatch::manage::box_is_free` first, the check that `sessions_prompt` uses.
  Behind a draft their Enter would send both. Another agent's box can't be
  read, so there they don't wait for it.
- **The paste and its Enter are one write for Claude Code (DEV-1805).** A key or
  a dialog cannot come between them. Other agents keep the gap in
  `pty::deliver`, because one write was not tested with them.
- **Who is talking is the client's to say (DEV-1805).** `allele_sessions_prompt`
  puts a line above the prompt naming the calling session and saying it is not
  from the user. The app adds nothing, so other clients write their own.

### 4.11 One `AppState` per window; one `AppServices` per process

Each workspace window is its own `AppState` entity (DEV-1506). What there
must be exactly one of lives in the `app_services::AppServices` GPUI global,
started once by `app_services::start` before any window opens: the control
socket and its router, the hook-event watcher, the remote service, the paired
Macs' status feed, the updater, usage, the decision book, the pairing and
remote alerts, keep-awake, and the app-scope action handlers.

- **Shared state is `Rc<RefCell<_>>`, borrowed briefly.** `AppState.update`,
  `.usage` and `.decisions` point at the process's copy. Never hold a borrow
  across a call that can reach another window: drop it first.
- **Per-process work goes to a window through `open_windows`.** Actions run in
  `open_windows::active` (the window in front, or the last one that was).
  Control-socket requests that name a session go to `open_windows::owner`;
  list requests ask every window and join the answers; a hook event goes to
  the first window whose `claims_hook_event` is true.
- **A window never reads itself through the registry.** Reading an entity
  that is being updated panics, so code running inside one window uses
  `open_windows::others(cx)`, which leaves the caller out.
- **Each window publishes its own part of the status feed** (`feed_part`), and
  its part is removed when the window is released.
- **A project's Git remote is read in the background and kept on `Project`**
  (`startup::project_remotes`, DEV-2028), because the feed and the project list
  are built on the foreground thread. Only `sync::identity::shareable_remote`'s
  form is kept, so nothing sent to a paired Mac holds credentials or a local
  path, and `sync::identity::resolve` is the one place that matches two Macs'
  projects.
- **Quit is for every window.** Each records an orderly quit and writes what
  it has before `startup::actions::exit` ends the process. One dialog totals
  every window's sessions, its answers apply to them all, and the workspaces
  ticked to reopen are written to `~/.allele/reopen-workspaces.json` for the
  next launch to open again, each in its window (DEV-1507).
- **An App-scope handler that touches a window defers first.** A key or menu
  action runs inside the front window's update, and a window cannot be updated
  inside its own update (the call returns an error and does nothing). Handlers
  that update a window by its handle start with `cx.defer` (DEV-1507).
- **Closing a window closes its workspace.** `startup::window::request_close`
  asks first when a session is working or waiting on you, then records the
  close as a quit for that workspace alone (W8).
- **A workspace is open in one window at most.** `startup::window::open_workspace`
  is the only way to open one; it brings an open one forward instead. Launch,
  ⌘N and closing the last workspace window show the welcome window.
- **A workspace window keeps its own files.** Its sessions, archives, sidebar
  order and frame go to `~/.allele/state/<folder>.json`; its projects and their
  settings to its `workspace.toml`. It never writes `settings.json`'s project
  list, which belongs to the all-projects window until DEV-1508 imports it.
  Project settings resolve over `AppState::scope_settings` (Allele's settings
  under the workspace's `[settings]`), not `user_settings` directly.
- **Every state file counts** for the session-folder move and the orphan sweep
  (`clone::launch::settle`): a workspace that is not open still owns its session
  folders. If one cannot be read or saved, nothing is swept at that launch. The
  sweep never takes a folder whose marker or name matches a live session, or one
  it cannot recognise as a session folder.
- **A damaged state file is never saved over** (`state::damaged`, DEV-1635).
  Opening its window, or saving to it, first renames it to
  `<name>.unreadable-<seconds>`. While such a copy exists, no launch moves or
  sweeps a session folder and no archive expires; the workspace's window and the
  welcome window say where the file is. Open a state file you will save to with
  `damaged::open`, never `PersistedState::load_from`.

## 5. Extension recipes

Standard "how do I add X?" walkthroughs.

### 5.1 Add a new PendingAction

1. Pick the appropriate family enum in `actions.rs`
   (`SessionAction`, `DrawerAction`, etc.) — or add a new family with
   its `From<...>` impl if none fits
2. Add the variant with a doc comment explaining when it fires
3. In `pending_actions.rs`, add a match arm in
   `handle_<family>_action` implementing the behaviour
4. If state was mutated: call `self.mark_state_dirty()` or
   `mark_settings_dirty()`
5. If focus should NOT return to the terminal:
   `*skip_refocus = true`
6. Call sites enqueue via `FamilyAction::Variant.into()`:
   `this.pending_action = Some(SessionAction::Foo.into());`

### 5.2 Add a new persistence repository

1. Define the trait in `repositories.rs` with `load` and `save`
2. Implement the JSON-file version delegating to the data type's
   existing load/save (preserves seed/atomic-write logic)
3. Implement an `InMemory*` version under `#[cfg(test)]`
4. Add field to `Repositories` struct; wire in
   `Repositories::production()`
5. Update `AppState.repos` usages; replace any inline IO with
   `self.repos.<new>.save(&data)`

### 5.3 Add a new platform adapter

1. Decide whether it goes in an existing trait (`SystemShell`,
   `BrowserIntegration`, etc.) or warrants a new one
2. Define the method with a `&self` receiver returning a clear
   result type (avoid `()` for anything that can fail silently)
3. Implement in `platform/apple.rs`; add a `tracing::warn!` stub in
   `platform/unsupported.rs`
4. Callers route through `self.platform.<adapter>` on `AppState` OR
   `platform::global().<adapter>` at deep leaves

### 5.4 Add a new sub-struct field to AppState

Only compose a new sub-struct if **three or more** related fields
cluster together. For 1-2 fields, keep them loose on `AppState`.
- Define the sub-struct in `app_state.rs` near the others
- Add field to `AppState`; initialize in the struct literal in
  `main.rs`
- Access patterns: `self.<cluster>.<field>`

### 5.5 Add a new action family

Justify to yourself: does this genuinely not fit in any existing
family? If yes:
1. Define `FooAction` enum in `actions.rs`
2. Add `From<FooAction> for PendingAction` impl
3. Add `PendingAction::Foo(FooAction)` wrapper variant
4. Add `handle_foo_action` to `pending_actions.rs` and a delegator
   arm in `dispatch_pending_action`

### 5.6 Write a handler-level test

Handlers take `&mut Window` and `&mut Context<AppState>`, so testing one
means standing a real `AppState` up inside a headless GPUI window. That is
what `app_state::fixture::Fixture` is for (`#[cfg(test)]`): it builds the
struct literal with the `InMemory*Repository` fakes from
`repositories::fakes` in `AppState.repos`, so nothing the test does can
reach `~/.config/allele` or `~/.allele`.

```rust
#[gpui::test]
fn toggling_the_sidebar_is_persisted(cx: &mut TestAppContext) {
    let fx = Fixture::new(cx);

    let dirty = fx.dispatch(SidebarAction::ToggleSidebar, cx);
    assert_eq!(dirty, (/* state */ false, /* settings */ true));

    fx.checkpoint(cx);
    assert!(!fx.settings.snapshot().sidebar_visible);
}
```

1. Build the fixture: `Fixture::new(cx)` for an empty app,
   `Fixture::with_projects(..)`, or `Fixture::build(FixtureSpec { .. }, cx)`
   to seed projects, settings, persisted state and the active cursor
2. Drive the action with `fx.dispatch(SomeAction::Variant, cx)` — it goes
   through `dispatch_pending_action`, so the stale-confirmation guard and
   the refocus epilogue run exactly as they do in production
3. Assert **persistence intent**, not a write: `dispatch` returns
   `(state_dirty, settings_dirty)` as the handler left them. Asserting on
   `repos` before a checkpoint would be asserting the wrong contract —
   §7.2 says handlers mark, the coordinator writes
4. Call `fx.checkpoint(cx)` to run `checkpoint_persistence()`, then assert
   on `fx.settings.snapshot()` / `fx.state.snapshot()`, and on
   `save_count()` where write coalescing is the thing under test
5. Reach the live struct with `fx.update(cx, |state, window, cx| ..)` for
   anything the helpers don't cover

Two things to know before extending it:

- **A handler that calls `cx.notify()` schedules a redraw, and the real
  `Render::render` ends in `checkpoint_persistence()`.** The flags can
  therefore already be drained by the time the *next* `update` runs. That
  is the coordinator working, not a fixture artefact — it is why intent is
  captured in-band by `dispatch` rather than read back afterwards.
- **The fixture is not a full replica of the production window.** Its text
  inputs are created bare, without the `cx.subscribe` wiring `main.rs`
  attaches, and no terminals are spawned. Handlers that spawn a PTY, open a
  native dialog, or shell out to git are out of scope; the state-transition
  half of the dispatcher is what this covers.

See `pending_actions.rs`'s test module for worked examples across the
sidebar, project, settings and archive families.

---

## 6. The macOS coupling status

As of this writing, the Linux target **compiles cleanly** via
`cargo check`, but many features are stubs (see
`platform/unsupported.rs`). Specifically:

| Feature | macOS | Linux |
|---------|-------|-------|
| APFS clone | libc::clonefile | full recursive copy (slow, correct) |
| Chrome integration | AppleScript | stub (UnsupportedBrowser) |
| Open URL | `open(1)` | `xdg-open` |
| Reveal in files | `open -R` | `xdg-open` on parent dir |
| Play sound | `afplay` | debug log only |
| Fatal dialog | `NSAlert` | `tracing::error!` only |
| Clipboard images | Cocoa pasteboard | macOS-only (gated) |
| About panel | `NSApp` about panel | macOS-only (gated) |
| PTY | rustix-openpty | rustix-openpty (Unix) |
| App menu | AppKit | ? (GPUI-dependent) |

Treat the Linux build as a **compile target, not a release target**,
until the stub behaviours are replaced with real implementations.

---

## 7. What NOT to do

Some recurring "fixes" that would undo recent architectural work.

### 7.1 Don't call `eprintln!`

Use `tracing::{info, warn, error}`. The crate-level `ALLELE_LOG`
env filter depends on consistent tracing usage.

### 7.2 Don't call `save_state()` / `save_settings()` from handlers

Use `mark_state_dirty()` / `mark_settings_dirty()`. The coordinator
at the render tick coalesces writes.

The same rule bans a handler building its own `Settings` value and
calling the data type's inherent `save()` on it — that is the same
bypass wearing a different hat. Two things go wrong, and neither is
visible:

1. **No coalescing.** Dragging the font-size slider wrote settings.json
   on every step (DEV-520).
2. **It escapes `AppState.repos`.** An inherent `save()` goes straight
   to `~/.config/allele/settings.json` — *including under `cargo test`*,
   where it writes the developer's real config and no fixture can
   intercept it.

Enforced by `only_the_coordinator_saves_directly` in
`tests/architecture.rs`, which flags any argument-less `.save()` inside
an `impl AppState` block outside `checkpoint_persistence`. The arity is
the tell: the sanctioned call passes the value
(`self.repos.settings.save(&settings)`), every bypass takes none.

### 7.3 Don't reach for `platform::global()` from `AppState` methods

Use `self.platform` instead. The global is a concession for leaf
GPUI entities that can't realistically accept injected dependencies;
reaching for it from a place that has `self` is anti-pattern.

### 7.4 Don't sprinkle `#[cfg(target_os = "macos")]` in business logic

Put platform variance behind the adapter traits. If a new macOS-only
primitive is needed, add it to the appropriate `SystemShell` /
`BrowserIntegration` / `CloneBackend` trait.

### 7.5 Don't add impl AppState blocks that bypass PendingAction

Mutation from listeners MUST go through `pending_action`. Direct
`this.foo = bar; cx.notify()` inside a listener can land inside a
borrow-of-AppState that the render tree is still holding — leading
to the ArenaRef panic.

### 7.6 Don't use `anyhow::Result<T>` for new public functions

Use `crate::errors::Result<T>` (typed `AlleleError`). Anyhow is
fine for internal helpers where the error category is stable; public
API boundaries should use the typed surface.

### 7.7 Don't introduce a new god-object

If you find yourself adding more than 3 fields to `AppState`
directly (not inside a sub-struct), stop and ask whether a new
sub-struct / entity is warranted. The god-object was removed once;
it doesn't need to come back.

### 7.8 Don't log to stdout in `--mcp-serve`

In MCP mode **stdout is the JSON-RPC frame stream**. A single log line
written there desynchronises the client's parser, and the symptom points
at the wrong layer entirely — it presents as a malformed server, so the
next person debugs the protocol code rather than the logging.

`dispatch::mcp::exit_if_serving()` installs `errors::init_tracing_stderr()`
as its first side effect, and nothing above it in `main` may write to
stdout or log. Keep any new MCP-mode diagnostics on stderr. This applies to
anything built over stdio, not just this server.

Exactly two things precede it, both deliberately: `cli::classify` and
`paths::launch_root`. Both are pure — they return a value, a refusal goes
to stderr, and neither touches the filesystem. They have to come first for
the opposite reason: the server resolves its control socket through
`paths`, so before DEV-943 — when the hand-off really was the first line
of `main` — an MCP client launched with `--sandbox` or `ALLELE_HOME`
silently served the **live** app. The ordering is therefore a pair of
constraints, not one: decide the root above the hand-off, claim stdout
inside it, and put nothing else in between.

Every unit test passed with the stdout bug present, and every unit test
passed with the wrong-root bug present too. Both were found by driving the
server by hand — a test that rebuilds an expected value cannot see a
defect that lives in the order two correct functions run. `cargo test`
covers which socket each launch picks
(`dispatch::mcp::tests::the_socket_follows_the_launch_root`); it cannot
cover `exit_if_serving` itself, which ends in `process::exit`.

### 7.9 Don't let the control socket raise UI

`dispatch::handler` and `dispatch::create` answer a caller that is not a
person. Allele's normal creation path raises a Relocate modal on a missing
source and a confirmation on a dirty worktree; both conditions are checked
*first* so the modal is never reached, and a dirty tree is refused rather
than proceeded with. A prompt nobody can answer is a hang, and a hang is
the failure this whole surface exists to avoid — see
`ErrorCode::AlleleNotRunning`, which allele can never send because a
refused `connect()` is what makes "not running" legible.

**Adding a project is not for agents** (DEV-2030). `projects_add` is refused on
`control.sock`. A paired Mac's reaches `remote::control`, which needs `control`
and `add_projects` for that peer and hands it to `project_adds`, never to the
dispatch handler. The request says which repository, and never a folder or how to
sign in. One clone runs per repository, on its own thread: a second request, or
the first one after a lost connection, follows it. It is cloned into a temporary
folder and renamed when complete.

**A ready check runs outside any session** (DEV-2031), so `projects_check` is refused
on `control.sock` too; a create with `auto` asks for one itself. A paired Mac needs `control`. `ready` runs the project's own
command on a thread, one per project, and kills its process group after 60 seconds.
What it can't find out is "not ready", never a pass. Only the reason and the time go
to another Mac; the output stays in a file that only this user can read.

The same holds for **paired machines** (DEV-1161). `remote::control` hands a
peer's request to the very drain `control.sock` feeds, so it meets the same
non-interactive handler — and it must not bring the window forward either: a
person at the other Mac is not at this one. `tests/architecture.rs` allows a
window-raising call (`activate`, `activate_window`) only in `src/main.rs`,
`src/notifications.rs` (a click on a notification),
`src/startup/actions.rs`, `src/startup/window.rs` (opening a workspace, or
bringing its window forward) and `src/welcome.rs` (⌘N and the welcome
window), which act for the person at this machine. Nothing in `dispatch`
opens a workspace: a `sessions.create` for a project no open window holds is
refused, not answered by opening one.

### 7.10 A session address is never derived from its name

A session carries two names. Allele's label is mutable — the sidebar renames
it, and auto-naming rewrites it seconds after the first prompt lands. The
Claude Code process name is whatever `--name` said at spawn and is immutable
for the life of that process. `SendMessage` and `ListAgents` resolve against
the *process* name.

Allele cannot reconcile them. It cannot rename a live agent process and it
does not own the resolver, so every design that keeps the two names in sync
is unbuildable from here. It also should not want to: auto-naming exists
precisely to change the label after the fact.

So `dispatch::address` derives an address from process identity instead —
the `uds:` messaging socket the agent binds for itself. **Nothing on the
addressing path reads a label.** A rename touches `Session::label` and only
`Session::label`, so it cannot break messaging; and two sessions can share a
name but cannot share a pid, so an address cannot silently reach the wrong
session.

Two corollaries worth keeping:

- **Verified or null, never guessed.** The socket directory is a Claude Code
  implementation detail. A path is only handed out when something is bound
  there, so a moved directory degrades to "I don't know" — which a caller can
  act on — rather than to a confident wrong address, which it cannot.
- **Resolve at read time, never cache.** A `/clear` or a cold resume replaces
  the process and therefore the socket.

Found in production (DEV-440): three sessions finished substantial work and
stalled holding it, because each had been handed an address that was a
display string.

---

### 7.11 Don't make two feature modules depend on each other

`reader` renders Markdown through `rich::markdown`. That is the dependency
pointing the way it should — a reading surface using the shared renderer.

When `rich::markdown` needed syntax highlighting it reached back into
`reader::highlight`, and the two feature modules then depended on each other's
implementation modules, with `reader` exposing its own purely so `rich` could
borrow them. Rust permits the cycle, nothing failed, and no test noticed — which
is exactly why it would have quietly got worse.

Shared capability belongs in a neutral module both consume. The highlighter was
never reader-specific: it maps an extension to a grammar and produces styled
runs. It now lives in `src/syntax/`, and `tests/architecture.rs` fails if
anything under `src/rich/` names `crate::reader` again.

The rule is deliberately directional. Banning every cross-feature reference
would ban the legitimate one too.

One trap worth knowing: there are **two** modules called `reader`. `crate::reader`
is the Project Reader; `crate::rich::reader` is DEV-31's transcript navigation,
which `rich_view` uses via `super::reader`. The rule matches `crate::reader`
only, because matching the bare name flags the wrong one.

### 7.12 Don't leave anything Allele spawns to guess the data root

An agent Allele spawns re-derives Allele's root from scratch, and nothing
in its situation tells it which instance started it. `--mcp-serve`
resolves the control socket through `paths::launch_root`, and the
registration Claude Code launches that server from — one global entry in
`~/.claude.json`, shared by every session on the machine — passes it no
flags. So the root has to arrive **per session**, on the spawned
process's environment, or not at all.

`paths::child_home_env()` is that value. `agents::build_command`
resolves it once and hands it to `AgentAdapter::event_integration`;
adapters take it as a parameter and never read `paths` themselves. Two
reasons, and the second is the one that bites: a second resolution chain
is how §7.8 happened, and `paths::init` fixes a process-global `OnceLock`
that one test in this binary already sets — an adapter reading it would
be racing that test, untestable in one branch and flaky in the other.

**The rule is every child, not every agent.** DEV-947 wired the agent and
left three doors open, and each reproduced its symptom by a different
route — the worst of them a drawer terminal, where no adapter runs at
all, so a `claude` typed in the drawer of a sandbox window drove the live
app (DEV-950, reproduced before it was fixed). There are now three places
the root is applied, all reading the one function:

| What | Where | Covers |
| -- | -- | -- |
| agent PTY | `AgentAdapter::event_integration`, via `build_command` | every adapter — the trait **default exports it**, so an adapter that overrides nothing still carries it |
| any terminal | `terminal::pty_terminal::pty_env` | drawer shells, the agent PTY, anything added later |
| `startup` / `shutdown` | `paths::overlay_child_home` at both call sites | project scripts, which are arbitrary shell |

An exception list is what went wrong the first time, so there isn't one.
A binary that ignores `ALLELE_HOME` loses nothing by being handed it,
which is why a `Generic` agent gets it too (decided 12 Oct 2026).

**Ordering is a real choice.** The root goes on *after* the project's
declared environment (§DEV-485) in both the PTY and the script paths, so
a project that declares `ALLELE_HOME` cannot point a drawer shell at an
instance this app is not. That follows the precedence those sites already
had — project config loses to wiring the app needs to be right — and it
only bites when there is an instance root to win with: on an ordinary
launch the value is `None` and a declared one stands.

It has three answers, and the third is the one nobody predicts:

| this instance | the child is told |
| -- | -- |
| redirected | the root |
| the real home, nothing inherited | nothing — `launch_root` still owns that decision |
| the real home, but it inherited an `ALLELE_HOME` | a **blank** |

The blank exists because a child inherits the environment but not the
precedence. `--home` and `--sandbox` beat `ALLELE_HOME` for the process
that reads the flag; a child only sees the variable. So an instance
launched `--home $HOME` from a terminal inside a sandbox session would
run against the real home and hand its agent the sandbox — DEV-947
inverted. `launch_root_from` already reads a blank as no answer, which is
what makes stating one the way to say "the real home" out loud.

This is the spawn half of §7.8; neither half is sufficient alone, and
before DEV-947 only the flag half existed. The naming calls
(`naming::call_claude`, `call_opencode`) are the weakest case for the
rule and follow it anyway: one shot, no session, and `claude` runs
`--tools none`, normally without the user's MCP servers. But `opencode run` carries no such restriction and is
safe only while nothing registers an `allele` MCP server with opencode —
which is the same temporary accident this section says the opencode
adapter should not rely on. The external editor command is the one
genuine exclusion: it opens a file, and spawns nothing that resolves a
root.

### 7.13 Don't name `iroh` outside its adapter

Multi-machine (DEV-1159) talks to other Macs over iroh, but only
`src/remote/iroh_transport.rs` may name the crate. Everything else — pairing,
the remote listener, the UI — speaks `remote::PeerTransport` /
`remote::PeerConnection` and `remote::PeerId`. iroh types are translated into
crate types at that one file's edge.

Two reasons. A later adapter (Tailscale, plain LAN) stays a new file rather
than a rewrite (`Plans/MULTI-MACHINE-PROPOSAL.md` §3.1). And the code above the
seam stays testable without a network: `remote::link`'s reconnect logic is
tested against an in-memory transport. `tests/architecture.rs` enforces it,
matching `iroh` as a path's first segment so `remote::iroh_transport` itself is
not a false positive.

Related: the machine's secret key goes through `platform::SecretStore` (the
Keychain), never a file. A platform without a secure store refuses rather than
falling back to disk.

### 7.14 Don't run an endless animation at the display rate

GPUI's `Animation::repeat` and `Window::request_animation_frame` ask for a new
frame on every display frame, and one new frame lays out and paints the whole
window. One pulsing dot used most of a core that way (DEV-2081). For an
animation that never ends, use `crate::motion`: all of them share one timer and
move a few times a second. Animations that end (`with_animation` without
`.repeat()`) are fine.

Enforced by `no_animation_runs_at_the_display_rate` in `tests/architecture.rs`.

## 8. Open follow-ups

Known work not yet landed, in rough priority order:

- **Split `main.rs`.** It sits at exactly the §7.7 5000-line ratchet, so
  the next line added there fails the gate. It will present as *that
  change* being wrong rather than as accumulated debt, which is what makes
  it worth doing before someone loses an afternoon to it. Candidates: the
  `Render` impl, the macOS app menu, and the startup task wiring.
- Adopt `AlleleError` in the remaining `git::*` functions
  (`auto_commit_if_dirty`, `delete_ref`, `list_archive_refs`, etc.)
- Extend repositories: `ScratchPadRepository`, `ArchivesRepository`
- `unwrap()` audit in `session_ops.rs` + `pending_actions.rs`
  (started; see `docs/unwrap-audit.md` if present)
- CDP-based `BrowserIntegration` for Linux (currently stub). The maintainer
  wants this reviewed as a separate decision — don't unilaterally
  add it.
- Windows port: rustix-openpty is Unix-only; needs a Windows PTY
  backend (ConPTY) gated behind `cfg(windows)`.
- Broaden handler-level test coverage. `app_state::fixture::Fixture`
  (§5.6) landed with tests across four of the eight `PendingAction`
  families — sidebar, project, settings, archive. The session and drawer
  families are the gap, and they are the hard ones: their handlers spawn
  PTYs and shell out to git, which the fixture deliberately does not fake.

---

## 9. For AI agents reading this

Context compression will eat this file across conversations. Before
making non-trivial changes:

1. Re-read this file
2. Re-read `CLAUDE.md` and `MEMORY/` if present
3. Check recent `git log --oneline -20` for the last few refactor
   decisions — each commit message explains its rationale
4. Run `cargo check` on both macOS and Linux (via Docker) before
   claiming a change is clean; the Linux path is easy to break
   accidentally

The seven patterns above (command, adapter, repository, dirty-flag,
sub-struct composition, typed errors, platform singleton escape
hatch) are not the only valid patterns — but any new pattern should
be explicit, documented, and reserved for real problems.
