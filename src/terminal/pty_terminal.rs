use alacritty_terminal::event::{Event as AlacEvent, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, Msg, Notifier};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config as TermConfig, Term};
use alacritty_terminal::tty::{self, Options as PtyOptions, Shell};
use flume::{Receiver, Sender};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};
use tracing::warn;

use super::put_back::PutBack;

/// Grace window between SIGTERM and SIGKILL when tearing down a PTY's
/// child process group on drop. Short enough that a UI "close tab" feels
/// instant; long enough that well-behaved servers (vite, rails) can flush.
const TERM_GRACE: Duration = Duration::from_millis(750);

/// Cleanup callback run when a `PtyTerminal` is dropped, before the
/// process-group kill path. See `PtyTerminal::on_close`.
pub type CleanupHook = Box<dyn FnOnce() + Send + 'static>;

/// A command to run in the PTY
pub struct ShellCommand {
    pub program: String,
    pub args: Vec<String>,
    /// Extra environment variables applied on top of the inherited env when
    /// the PTY is spawned. Used by agent adapters to pass session context to
    /// their event integration (e.g. opencode's `ALLELE_SESSION_ID`).
    pub env: Vec<(String, String)>,
}

impl ShellCommand {
    pub fn with_args_env(
        program: impl Into<String>,
        args: Vec<String>,
        env: Vec<(String, String)>,
    ) -> Self {
        Self {
            program: program.into(),
            args,
            env,
        }
    }
}

/// Terminal size in cells and pixels
#[derive(Debug, Clone, Copy)]
pub struct TermSize {
    pub cols: u16,
    pub rows: u16,
    pub cell_width: u16,
    pub cell_height: u16,
}

impl Default for TermSize {
    fn default() -> Self {
        Self {
            cols: 80,
            rows: 24,
            cell_width: 8,
            cell_height: 16,
        }
    }
}

impl Dimensions for TermSize {
    fn total_lines(&self) -> usize {
        self.rows as usize
    }

    fn screen_lines(&self) -> usize {
        self.rows as usize
    }

    fn columns(&self) -> usize {
        self.cols as usize
    }
}

impl From<TermSize> for WindowSize {
    fn from(size: TermSize) -> Self {
        WindowSize {
            num_cols: size.cols,
            num_lines: size.rows,
            cell_width: size.cell_width,
            cell_height: size.cell_height,
        }
    }
}

/// Event listener that forwards alacritty events over a channel
#[derive(Clone)]
pub struct JsonEventListener {
    tx: Sender<AlacEvent>,
    put_back: Arc<PutBack>,
}

impl JsonEventListener {
    fn new(tx: Sender<AlacEvent>, put_back: Arc<PutBack>) -> Self {
        Self { tx, put_back }
    }
}

impl EventListener for JsonEventListener {
    fn send_event(&self, event: AlacEvent) {
        // Sent for each piece of output, once it is on the screen.
        if matches!(event, AlacEvent::Wakeup) {
            self.put_back.note_output(Instant::now());
        }
        let _ = self.tx.send(event);
    }
}

/// Wrapper around alacritty_terminal + PTY
pub struct PtyTerminal {
    pub term: Arc<FairMutex<Term<JsonEventListener>>>,
    pub pty_tx: Notifier,
    pub events_rx: Receiver<AlacEvent>,
    pub size: TermSize,
    pub exited: bool,
    /// Set to true when Bell event is received, cleared by consumer.
    pub bell_pending: bool,
    /// Bytes sent through `write`; see `bytes_written`.
    #[cfg_attr(not(test), allow(dead_code))]
    bytes_written: std::sync::atomic::AtomicUsize,
    /// When a person last typed here, from any keyboard; see `write_typed`.
    typed: Arc<Mutex<Option<Typed>>>,
    /// Whether an Escape put the prompt back in Claude Code's input box.
    put_back: Arc<PutBack>,
    /// Title set by terminal apps via OSC sequences.
    pub title: Option<String>,
    /// Pid of the process alacritty forked, captured at spawn. `None` on
    /// non-Unix or if the pid was unavailable.
    ///
    /// alacritty calls `setsid()` in the fork, so this pid leads *a* process
    /// group — but not necessarily the one running the user's job. Which it is
    /// depends on how the terminal was spawned:
    ///
    /// - **Agent PTYs** exec the agent binary directly, with no wrapping shell.
    ///   Here this pid *is* the job, and `killpg` on it reaches everything.
    /// - **Drawer tabs** spawn with `command: None`, which becomes alacritty's
    ///   `default_shell_command`: `/usr/bin/login -flp <user> /bin/zsh …`.
    ///   `login` forks, the interactive shell re-groups, and job control puts
    ///   each job in a group of its own. This pid is `login`'s — three groups
    ///   away from the dev server.
    ///
    /// So this alone is not enough to tear a drawer tab down; see `master`.
    child_pid: Option<u32>,
    /// Our own duplicate of the PTY master descriptor. `None` on non-Unix.
    ///
    /// Exists so `Drop` can ask `tcgetpgrp` which process group is in the
    /// foreground — that is the group actually running the user's job, and the
    /// one `child_pid` cannot identify for a drawer tab.
    ///
    /// Released before the event loop shuts the PTY down: the kernel delivers
    /// SIGHUP when the *last* descriptor to the master closes, and SIGHUP is
    /// what does most of the killing here. Holding this open would suppress it.
    ///
    /// Also released the moment the child exits (see `drain_events`). A
    /// finished session keeps its `PtyTerminal` alive to show its last screen,
    /// and holding this until drop leaked one `/dev/ptmx` per ended session
    /// until the machine-wide `kern.tty.ptmx_max` was exhausted (DEV-1377).
    master: Option<std::fs::File>,
    /// Cleanup callbacks to run when this terminal is dropped. Fired in
    /// LIFO order (defer semantics) before the kill path, so hooks can
    /// still read outside state.
    cleanup_hooks: Vec<CleanupHook>,
}

/// The environment every PTY starts with, in precedence order: terminal
/// capability vars, the project's declared environment on top of those, and
/// this instance's data root over both. The command's own `env` is merged on
/// top of all of it back in [`PtyTerminal::spawn`], so for an agent PTY the
/// adapter's value is the one that lands — the same root, resolved by the same
/// [`crate::paths::child_home_env`] call, which is why the two cannot disagree.
///
/// The root is last deliberately. `extra_env` is the project's own declaration
/// (DEV-485), and a project that declares `ALLELE_HOME` would otherwise point a
/// drawer shell — and the `claude` someone types in it — at an instance this
/// app is not, which is the bug one layer down. It follows the precedence this
/// block always had: project config loses a collision with wiring the app needs
/// to be right. On an ordinary launch `allele_home` is `None` and a declared
/// value stands, so the override only bites where correctness demands it.
///
/// Drawer shells get it for the same reason the agent PTY does and could not
/// get it the same way: no adapter runs for a bare shell, so
/// `AgentAdapter::event_integration` never sees one (DEV-950). Doing it here
/// covers the drawer, the agent PTY and any terminal added later, in one place.
fn pty_env(extra_env: Vec<(String, String)>, allele_home: Option<&str>) -> HashMap<String, String> {
    let mut env = HashMap::new();
    env.insert("TERM".to_string(), "xterm-256color".to_string());
    env.insert("COLORTERM".to_string(), "truecolor".to_string());
    // Ensure locale is set for proper unicode rendering
    env.insert("LANG".to_string(), "en_AU.UTF-8".to_string());
    env.insert("LC_ALL".to_string(), "en_AU.UTF-8".to_string());
    // Force Claude Code into alt-screen render mode (its own internal
    // scrollback) so primary-screen CSI 2J + cursor-positioning repaints
    // don't duplicate viewport content into our terminal scrollback.
    // Harmless for non-CC processes that ignore the variable.
    env.insert("CLAUDE_CODE_NO_FLICKER".to_string(), "1".to_string());

    // Project-declared vars land before the command's own, so an adapter
    // integration var always wins a collision with project config.
    for (k, v) in extra_env {
        env.insert(k, v);
    }

    if let Some(root) = allele_home {
        env.insert(crate::paths::HOME_ENV.to_string(), root.to_string());
    }

    env
}

/// Turn a PTY-open failure into something a person can act on.
///
/// macOS caps pseudo-terminals machine-wide at `kern.tty.ptmx_max` (511 by
/// default) and reports hitting it as ENXIO from `/dev/ptmx`, which reads as
/// "Device not configured". That says nothing about the cause, which is
/// almost always too many terminals held open somewhere on the machine
/// (DEV-1377). Any other error passes through unchanged.
fn pty_open_error(err: std::io::Error) -> anyhow::Error {
    if err.raw_os_error() != Some(libc::ENXIO) {
        return err.into();
    }
    let limit = ptmx_max().map(|n| format!(" ({n})")).unwrap_or_default();
    let held = open_ptmx_count()
        .map(|n| format!(" Allele holds {n} of them."))
        .unwrap_or_default();
    warn!("PTY creation hit the machine terminal limit{limit}:{held} ({err})");
    anyhow::anyhow!(
        "machine terminal limit reached{limit} — this Mac has no pseudo-terminals left.{held} \
         Close terminals or sessions you no longer need, then try again."
    )
}

/// `kern.tty.ptmx_max`: the machine-wide cap on open PTYs.
#[cfg(target_os = "macos")]
fn ptmx_max() -> Option<i32> {
    let mut value: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>();
    let name = c"kern.tty.ptmx_max";
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&mut value as *mut libc::c_int).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (rc == 0).then_some(value)
}

#[cfg(not(target_os = "macos"))]
fn ptmx_max() -> Option<i32> {
    None
}

/// How many PTY master descriptors (`/dev/ptmx`) this process holds open.
///
/// Each live terminal accounts for two: alacritty's master and our duplicate
/// of it. A finished terminal should account for none. Used to explain a
/// terminal-limit failure, and by the DEV-1377 regression test.
#[cfg(target_os = "macos")]
pub fn open_ptmx_count() -> Option<usize> {
    let max_fd = unsafe { libc::getdtablesize() };
    if max_fd <= 0 {
        return None;
    }
    let mut buf = [0u8; libc::MAXPATHLEN as usize];
    let count = (0..max_fd)
        .filter(|&fd| {
            let rc = unsafe { libc::fcntl(fd, libc::F_GETPATH, buf.as_mut_ptr()) };
            rc == 0
                && std::ffi::CStr::from_bytes_until_nul(&buf)
                    .is_ok_and(|path| path.to_bytes() == b"/dev/ptmx")
        })
        .count();
    Some(count)
}

#[cfg(not(target_os = "macos"))]
pub fn open_ptmx_count() -> Option<usize> {
    None
}

/// Lines of scrollback every PTY terminal keeps. A screen mirror needs it too
/// (`DiffProducer::with_history_limit`).
pub const SCROLLBACK_LINES: usize = 10_000;

/// The last thing a person typed into a terminal (DEV-1805).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Typed {
    pub at: SystemTime,
    /// It was Enter. After any other key, a turn that starts was started by
    /// something else, and what they typed may still be in the input box.
    pub enter: bool,
}

fn stamp(typed: &Mutex<Option<Typed>>, enter: bool) {
    *typed.lock().unwrap_or_else(|e| e.into_inner()) = Some(Typed {
        at: SystemTime::now(),
        enter,
    });
}

impl PtyTerminal {
    /// Create a terminal running a specific command in a specific directory
    /// `extra_env` is applied on top of the inherited environment before the
    /// command's own vars. It is a separate parameter rather than part of
    /// `ShellCommand` because the drawer spawns bare shells with no command at
    /// all, and those are exactly the terminals a project most needs to
    /// configure. See DEV-485.
    pub fn spawn(
        size: TermSize,
        command: Option<ShellCommand>,
        working_dir: Option<PathBuf>,
        extra_env: Vec<(String, String)>,
    ) -> anyhow::Result<Self> {
        let (events_tx, events_rx) = flume::unbounded();
        let put_back = Arc::new(PutBack::default());
        let listener = JsonEventListener::new(events_tx, Arc::clone(&put_back));

        // Configure the terminal
        let term_config = TermConfig {
            scrolling_history: SCROLLBACK_LINES,
            ..Default::default()
        };

        // Create alacritty terminal
        let term = Term::new(term_config, &size, listener.clone());
        let term = Arc::new(FairMutex::new(term));

        // Build the environment every PTY starts with. Split out so the layering
        // is testable without a pty: the root a drawer shell is told is the only
        // thing standing between `claude` typed in a sandbox window and the live
        // app, and that is not something to leave to a manual check (DEV-950).
        let mut env = pty_env(extra_env, crate::paths::child_home_env().as_deref());

        // Build the shell configuration. Adapter-supplied env vars are
        // merged into the PTY environment here so agent event integrations
        // (e.g. opencode's ALLELE_SESSION_ID) reach the child process.
        let shell = command.map(|cmd| {
            for (k, v) in cmd.env {
                env.insert(k, v);
            }
            Shell::new(cmd.program, cmd.args)
        });

        let cwd = working_dir
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("/"));

        // Configure PTY options
        let pty_options = PtyOptions {
            shell,
            working_directory: Some(cwd),
            env,
            drain_on_exit: true,
            #[cfg(target_os = "windows")]
            escape_args: true,
        };

        // Spawn the PTY
        let window_id = 0;
        let pty = tty::new(&pty_options, size.into(), window_id).map_err(pty_open_error)?;

        // Capture what we need before the event loop takes ownership of the Pty.
        #[cfg(unix)]
        let child_pid = Some(pty.child().id());
        #[cfg(not(unix))]
        let child_pid: Option<u32> = None;

        // Duplicate the master so `Drop` can read the foreground process group
        // off it. `try_clone` failing is not fatal — we lose the ability to
        // identify the job's group and fall back to SIGHUP plus `child_pid`,
        // which is the behaviour that shipped before DEV-449.
        #[cfg(unix)]
        let master = pty.file().try_clone().ok();
        #[cfg(not(unix))]
        let master: Option<std::fs::File> = None;

        // Start the event loop (reads PTY output → feeds to Term)
        let event_loop = EventLoop::new(term.clone(), listener, pty, false, false)?;
        let pty_tx = Notifier(event_loop.channel());
        let _io_thread = event_loop.spawn();

        Ok(Self {
            term,
            pty_tx,
            events_rx,
            size,
            exited: false,
            bell_pending: false,
            bytes_written: std::sync::atomic::AtomicUsize::new(0),
            typed: Arc::default(),
            put_back,
            title: None,
            child_pid,
            master,
            cleanup_hooks: Vec::new(),
        })
    }

    /// Pid of the agent process this terminal is running.
    ///
    /// alacritty execs the agent binary directly — there is no wrapping shell —
    /// so this is the agent's own pid, which is what names its messaging socket.
    /// See [`crate::dispatch::address`]: it is the basis of the only session
    /// address that a rename cannot break.
    pub fn child_pid(&self) -> Option<u32> {
        self.child_pid
    }

    /// Register a callback to run when this terminal is dropped. Hooks
    /// fire in LIFO order (latest registration runs first) before the
    /// PTY is killed, so they can still observe app state. Panics in a
    /// hook are caught and logged — one bad hook won't skip the rest.
    pub fn on_close<F>(&mut self, hook: F)
    where
        F: FnOnce() + Send + 'static,
    {
        self.cleanup_hooks.push(Box::new(hook));
    }

    /// A handle a screen mirror captures from (DEV-1165). Weak, and carrying
    /// the scrollback limit this terminal was built with.
    ///
    /// It also writes input (DEV-1166): the same `Msg::Input` [`Self::write`]
    /// sends, so a remote keystroke reaches the PTY exactly as a local one.
    /// The remote side checks `control` before every write.
    pub fn mirror_handle(&self) -> crate::terminal::mirror::SharedTerm<JsonEventListener> {
        let pty = self.pty_tx.0.clone();
        let typed = Arc::clone(&self.typed);
        let put_back = Arc::clone(&self.put_back);
        // Weak, as the mirror's own handle is.
        let term = Arc::downgrade(&self.term);
        crate::terminal::mirror::SharedTerm::new(&self.term, Some(SCROLLBACK_LINES)).with_input(
            Box::new(move |bytes: &[u8]| {
                stamp(&typed, bytes == b"\r");
                if let Some(term) = term.upgrade() {
                    put_back.note_input(&term, bytes, Instant::now());
                }
                pty.send(Msg::Input(bytes.to_vec().into())).is_ok()
            }),
        )
    }

    /// Write input bytes to the PTY. Whoever they come from, they can change
    /// what is in the agent's input box, so [`PutBack`] hears of all of them.
    pub fn write(&self, input: &[u8]) {
        self.put_back.note_input(&self.term, input, Instant::now());
        self.bytes_written
            .fetch_add(input.len(), std::sync::atomic::Ordering::Relaxed);
        let _ = self.pty_tx.0.send(Msg::Input(input.to_vec().into()));
    }

    /// Write what a person typed or pasted. The same as [`Self::write`], and
    /// remembers when, so `sessions_prompt` does not type into their draft
    /// (DEV-1805). Mouse reports and what Allele types itself are not this.
    pub fn write_typed(&self, input: &[u8]) {
        stamp(&self.typed, input == b"\r");
        self.write(input);
    }

    /// Whether an Escape put the prompt back in the input box, so that no
    /// turn runs and nothing else will say so.
    pub fn prompt_put_back(&self) -> bool {
        self.put_back.seen(&self.term, Instant::now())
    }

    /// Say that the agent drew something, for tests that draw by themselves.
    #[cfg(test)]
    pub fn note_output(&self) {
        self.put_back.note_output(Instant::now());
    }

    /// Whoever asked [`Self::prompt_put_back`] has acted on it.
    pub fn forget_put_back(&self) {
        self.put_back.forget();
    }

    /// A person's text is on its way in by another path, which presses Enter
    /// itself (the scratch pad).
    pub fn note_sent(&self) {
        stamp(&self.typed, true);
    }

    /// What a person last typed into this terminal, here or from a paired Mac.
    pub fn typed(&self) -> Option<Typed> {
        *self.typed.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Total bytes this view has sent through `write`. Lets tests prove an
    /// overlay feature typed nothing into the session (DEV-1262).
    #[cfg(test)]
    pub fn bytes_written(&self) -> usize {
        self.bytes_written
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Resize the terminal
    pub fn resize(&mut self, new_size: TermSize) {
        self.size = new_size;
        let _ = self.pty_tx.0.send(Msg::Resize(new_size.into()));
        self.term.lock().resize(new_size);
    }

    /// Drain pending events (call regularly to process PTY output)
    /// Returns true if there were events (meaning terminal needs redraw)
    pub fn drain_events(&mut self) -> bool {
        let mut had_events = false;
        while let Ok(event) = self.events_rx.try_recv() {
            had_events = true;
            match event {
                AlacEvent::ChildExit(_) | AlacEvent::Exit => {
                    self.exited = true;
                    // The event loop has already closed its own master on the
                    // way out; ours is now the only thing holding the PTY open.
                    // A finished session keeps its terminal for the final
                    // screen, often for days, so release it now rather than at
                    // drop (DEV-1377).
                    self.master = None;
                }
                AlacEvent::Bell => {
                    self.bell_pending = true;
                }
                AlacEvent::Title(title) => {
                    self.title = Some(title);
                }
                AlacEvent::ResetTitle => {
                    self.title = None;
                }
                _ => {}
            }
        }
        had_events
    }
}

impl Drop for PtyTerminal {
    fn drop(&mut self) {
        // Run cleanup hooks first (LIFO), while the PTY is still alive —
        // hooks may want to observe state before we tear things down.
        // Each hook is panic-caught so one failure doesn't skip the rest.
        while let Some(hook) = self.cleanup_hooks.pop() {
            if let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(hook)) {
                warn!("PtyTerminal cleanup hook panicked: {panic:?}");
            }
        }

        // Read the foreground process group off the master while the PTY is
        // still open. For a drawer tab this is the only way to learn which
        // group is running the user's job — `child_pid` is `login`'s.
        #[cfg(unix)]
        let foreground = self.master.as_ref().and_then(|f| {
            use std::os::unix::io::AsRawFd;
            let pgid = unsafe { libc::tcgetpgrp(f.as_raw_fd()) };
            (pgid > 0).then_some(pgid)
        });

        // Release our duplicate BEFORE asking the event loop to shut down, so
        // that its close is the last one and the kernel delivers SIGHUP.
        self.master = None;

        // Close the PTY master FD — this signals the event loop to drain
        // and the kernel will SIGHUP the foreground process group.
        let _ = self.pty_tx.0.send(Msg::Shutdown);

        // Belt-and-braces: some children ignore SIGHUP, daemonise, or have
        // disowned their controlling terminal. SIGTERM every group we know
        // about, then SIGKILL whatever outlives the grace. Done on a detached
        // thread so Drop (render-thread) stays non-blocking.
        #[cfg(unix)]
        {
            let groups = target_groups(self.child_pid.take(), foreground);
            if !groups.is_empty() {
                std::thread::spawn(move || kill_process_groups(groups));
            }
        }
    }
}

/// The process groups worth signalling when a terminal is torn down.
///
/// `child` is what alacritty forked; `foreground` is what `tcgetpgrp` reported.
/// For an agent PTY these are the same group and the result is one entry; for a
/// drawer tab running a dev server they differ, and both matter — the shell's
/// group so the shell goes, the job's group so the server does.
#[cfg(unix)]
fn target_groups(child: Option<u32>, foreground: Option<libc::pid_t>) -> Vec<libc::pid_t> {
    let mut groups = Vec::new();
    if let Some(pid) = child {
        groups.push(pid as libc::pid_t);
    }
    if let Some(pgid) = foreground {
        if !groups.contains(&pgid) {
            groups.push(pgid);
        }
    }
    groups
}

/// SIGTERM every group, wait for them to go, then SIGKILL whatever is left.
/// Runs on a detached thread so it can wait without blocking the caller.
#[cfg(unix)]
fn kill_process_groups(groups: Vec<libc::pid_t>) {
    // SIGTERM — ask nicely. ESRCH (no such process) is fine: alacritty's
    // event loop may have already reaped, or SIGHUP may have done the job.
    for &pgid in &groups {
        unsafe { libc::killpg(pgid, libc::SIGTERM) };
    }

    // Poll rather than sleeping the whole grace window.
    //
    // We deliberately do not `waitpid` (see below), so a pid can be reaped by
    // alacritty's event loop and returned to the OS at any point during the
    // wait — after which anything we signal lands on whoever holds the recycled
    // pid. Since `PtyTerminal::spawn` creates `setsid()` group leaders, the
    // plausible victim is another one of our own terminals. Returning the
    // instant the groups are gone keeps that window to tens of milliseconds
    // instead of the full grace. It narrows the hazard rather than removing it;
    // removing it needs allele to own the reaping (kqueue `EVFILT_PROC`).
    const POLL: Duration = Duration::from_millis(25);
    let deadline = std::time::Instant::now() + TERM_GRACE;
    loop {
        // killpg(pgid, 0) probes for a group's existence without signalling.
        if groups
            .iter()
            .all(|&pgid| unsafe { libc::killpg(pgid, 0) } != 0)
        {
            return;
        }
        if std::time::Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(POLL);
    }

    for &pgid in &groups {
        if unsafe { libc::killpg(pgid, 0) } == 0 {
            unsafe { libc::killpg(pgid, libc::SIGKILL) };
        }
    }
    // Do not waitpid — alacritty's EventLoop owns the Child and reaps it
    // when it drops. Waiting here would race with that reaper.
}

#[cfg(all(test, unix))]
mod tests {
    use super::{pty_env, target_groups};

    fn declared(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    /// The drawer door of DEV-950: a bare shell in a redirected instance has to
    /// be told which instance it is in, because no adapter runs for it and the
    /// instance's own environment has no `ALLELE_HOME` to inherit — so a
    /// `claude` typed in the drawer of a sandbox window drove the live app.
    #[test]
    fn a_redirected_root_reaches_every_pty() {
        let env = pty_env(Vec::new(), Some("/private/tmp/dev950"));
        assert_eq!(
            env.get(crate::paths::HOME_ENV).map(String::as_str),
            Some("/private/tmp/dev950"),
        );
        // Beside the terminal wiring, never instead of it.
        assert_eq!(env.get("TERM").map(String::as_str), Some("xterm-256color"));
    }

    /// The other half, and the deliberate one: an ordinary launch exports no
    /// root, so no live session's terminal carries one.
    #[test]
    fn an_ordinary_launch_puts_no_root_in_a_pty() {
        let env = pty_env(declared(&[("FOO", "bar")]), None);
        assert!(
            !env.contains_key(crate::paths::HOME_ENV),
            "ordinary launch exported a root: {env:?}",
        );
        assert_eq!(env.get("FOO").map(String::as_str), Some("bar"));
    }

    /// The ordering choice, pinned. `extra_env` is the project's own
    /// declaration (DEV-485) and the root goes on last, so a project cannot
    /// point a drawer shell at an instance this app is not. The precedence is
    /// the one this block always had: project config loses to wiring the app
    /// needs to be right.
    #[test]
    fn a_project_declared_root_loses_to_the_instance_root() {
        let env = pty_env(
            declared(&[(crate::paths::HOME_ENV, "/private/tmp/dev950-WRONG")]),
            Some("/private/tmp/dev950"),
        );
        assert_eq!(
            env.get(crate::paths::HOME_ENV).map(String::as_str),
            Some("/private/tmp/dev950"),
        );
    }

    /// …and on an ordinary launch there is no instance root to win with, so a
    /// project that declares one still gets what it asked for. That asymmetry
    /// is the reason the override above is safe to make.
    #[test]
    fn a_project_declared_root_stands_on_an_ordinary_launch() {
        let env = pty_env(
            declared(&[(crate::paths::HOME_ENV, "/private/tmp/somewhere-else")]),
            None,
        );
        assert_eq!(
            env.get(crate::paths::HOME_ENV).map(String::as_str),
            Some("/private/tmp/somewhere-else"),
        );
    }

    /// A blank is not an absence: it is this instance saying "the real home"
    /// out loud, so a child cannot resolve an `ALLELE_HOME` the parent itself
    /// inherited and then overrode with `--home` (DEV-947's inversion).
    #[test]
    fn a_blank_root_is_exported_as_a_blank() {
        let env = pty_env(Vec::new(), Some(""));
        assert_eq!(
            env.get(crate::paths::HOME_ENV).map(String::as_str),
            Some(""),
        );
    }

    /// An agent PTY execs the binary directly, so the forked pid *is* the
    /// foreground group. One entry, not a duplicate signal.
    #[test]
    fn agent_pty_yields_a_single_group() {
        assert_eq!(target_groups(Some(4242), Some(4242)), vec![4242]);
    }

    /// A drawer tab spawns `/usr/bin/login -flp <user> /bin/zsh …`; login forks,
    /// the shell re-groups, and job control gives the dev server a group of its
    /// own. Signalling only `child` — which is what shipped before DEV-449 —
    /// reaches login and leaves the server running.
    #[test]
    fn drawer_tab_yields_both_the_shell_and_the_job() {
        assert_eq!(target_groups(Some(8244), Some(8455)), vec![8244, 8455]);
    }

    /// `tcgetpgrp` can fail — no controlling terminal, or the master already
    /// closed. Falling back to the old behaviour beats signalling nothing.
    #[test]
    fn a_failed_tcgetpgrp_falls_back_to_the_child_group() {
        assert_eq!(target_groups(Some(8244), None), vec![8244]);
    }

    /// `tcgetpgrp` returns -1 on error and 0 is never a valid pgid; `Drop`
    /// filters both to `None` before this point, so nothing to signal.
    #[test]
    fn nothing_known_means_nothing_signalled() {
        assert!(target_groups(None, None).is_empty());
    }

    /// DEV-1377: macOS reports an exhausted `kern.tty.ptmx_max` as ENXIO,
    /// "Device not configured". The UI has to say what actually happened.
    #[test]
    fn enxio_names_the_machine_terminal_limit() {
        let msg = super::pty_open_error(std::io::Error::from_raw_os_error(libc::ENXIO)).to_string();
        assert!(msg.contains("machine terminal limit reached"), "{msg}");
        assert!(!msg.contains("Device not configured"), "{msg}");
    }

    /// Only the limit is reworded; any other failure keeps its own message.
    #[test]
    fn other_pty_errors_pass_through() {
        let msg =
            super::pty_open_error(std::io::Error::from_raw_os_error(libc::EACCES)).to_string();
        assert!(msg.contains("Permission denied"), "{msg}");
    }
}

/// DEV-1377: every way a terminal ends must hand its `/dev/ptmx` descriptors
/// back. The leak that prompted this held one per *finished* session, because
/// a finished session keeps its terminal to show the last screen; 509 of them
/// exhausted `kern.tty.ptmx_max` and no new session could start.
///
/// The count is per process, and other tests in this binary open PTYs of their
/// own on parallel threads, so the real work runs in a child process of its
/// own: the outer test re-executes this test binary with only the inner test
/// selected and one thread.
#[cfg(all(test, target_os = "macos"))]
mod ptmx_leak_tests {
    use super::{open_ptmx_count, PtyTerminal, ShellCommand, TermSize};
    use std::time::{Duration, Instant};

    const CHILD_ENV: &str = "ALLELE_DEV1377_ISOLATED";
    const INNER: &str = "terminal::pty_terminal::ptmx_leak_tests::cycle_terminals_in_isolation";
    /// At least the twenty the ticket asks for, per scenario.
    const CYCLES: usize = 20;
    /// Descriptors one live terminal holds: alacritty's master and our dup.
    const PER_LIVE: usize = 2;

    #[test]
    fn ended_terminals_release_every_ptmx() {
        let exe = std::env::current_exe().expect("test binary path");
        let out = std::process::Command::new(exe)
            .args([
                INNER,
                "--exact",
                "--ignored",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .output()
            .expect("re-run the test binary");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "isolated PTY cycle failed\n--- stdout\n{stdout}\n--- stderr\n{stderr}"
        );
        // A filter that matched nothing also exits 0; make sure it ran.
        assert!(
            stdout.contains("1 passed"),
            "isolated PTY cycle did not run\n{stdout}"
        );
    }

    #[test]
    #[ignore = "run in its own process by ended_terminals_release_every_ptmx"]
    fn cycle_terminals_in_isolation() {
        if std::env::var_os(CHILD_ENV).is_none() {
            return;
        }
        let baseline = count();

        // 1. The child exits on its own and the terminal is kept, as a Done
        //    session keeps it. This is the path that leaked.
        let mut finished: Vec<PtyTerminal> = (0..CYCLES).map(|_| spawn("exit 0")).collect();
        settle("finished children reported", || {
            finished.iter_mut().all(|t| {
                t.drain_events();
                t.exited
            })
        });
        settle_count("exited terminals still held", baseline);
        drop(finished);
        settle_count("exited terminals dropped", baseline);

        // 2. Discard: a running terminal is dropped.
        let live: Vec<PtyTerminal> = (0..CYCLES).map(|_| spawn("sleep 60")).collect();
        assert_eq!(
            count(),
            baseline + CYCLES * PER_LIVE,
            "the counter must see live terminals, or the other checks prove nothing"
        );
        drop(live);
        settle_count("live terminals discarded", baseline);

        // 3. Respawn: one slot whose terminal is replaced, as resume does.
        let mut slot = spawn("sleep 60");
        for _ in 0..CYCLES {
            slot = spawn("sleep 60");
            settle_count("terminal replaced", baseline + PER_LIVE);
        }
        drop(slot);
        settle_count("replacement discarded", baseline);

        // 4. A screen mirror (DEV-1165) that outlives its terminal holds none.
        let mut mirrors = Vec::new();
        for _ in 0..CYCLES {
            let terminal = spawn("sleep 60");
            mirrors.push(terminal.mirror_handle());
            drop(terminal);
        }
        settle_count("mirrored terminals discarded", baseline);
        drop(mirrors);
    }

    fn spawn(script: &str) -> PtyTerminal {
        PtyTerminal::spawn(
            TermSize::default(),
            Some(ShellCommand::with_args_env(
                "/bin/sh",
                vec!["-c".into(), script.into()],
                Vec::new(),
            )),
            Some(std::env::temp_dir()),
            Vec::new(),
        )
        .expect("spawn a PTY")
    }

    fn count() -> usize {
        open_ptmx_count().expect("count /dev/ptmx descriptors")
    }

    /// Closing is asynchronous: the event loop thread drops alacritty's master
    /// after it has waited on the child.
    fn settle_count(what: &str, expected: usize) {
        let mut last = count();
        settle(what, || {
            last = count();
            last == expected
        });
        assert_eq!(last, expected, "{what}");
    }

    fn settle(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !done() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting: {what} (open /dev/ptmx: {})",
                count()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
