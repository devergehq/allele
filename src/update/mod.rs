//! Allele updates itself from GitHub Releases (DEV-1494).
//!
//! It checks at launch and every six hours, downloads and verifies a newer
//! release in the background, and stages it. A staged update is installed
//! when Allele quits, by a detached helper that swaps the app once the
//! process has exited. Allele never restarts on its own while a session is
//! busy: the "Update now?" prompt appears only when nothing is running, and
//! "Quit and update" asks before it interrupts anything.
//!
//! The updater is on only in a build CI stamped with an update channel
//! (`ALLELE_UPDATE_CHANNEL`, set in `release.yml`) whose running bundle is
//! signed by our Apple team. `cargo run` and `bundle-mac.sh` builds never
//! check.
//!
//! - [`release`]: which release to take (pure).
//! - [`verify`]: sha256, signature and version checks.
//! - [`policy`]: busy/idle and when to prompt (pure).
//! - [`check`]: one check, download and verification (blocking).
//! - [`install`]: install location and the swap helper.
//! - [`ui`]: the prompt, the pill and the Settings card.
//!
//! Testing the swap without a release: in a debug build,
//! `ALLELE_UPDATE_TEST_ZIP=/path/Allele-vX.Y.Z-macos.zip` (with its `.sha256`
//! beside it) turns the updater on with that zip as the only source, and
//! skips the team check. `ALLELE_UPDATE_TEST_AUTO=update-now` (or `quit`)
//! then acts on the staged update without a click (`update-now-after-10s`
//! waits first, to leave time to tamper with it), and `confirm` opens the
//! Quit and update confirmation so it can be looked at. Release builds ignore
//! both variables.

pub(crate) mod check;
pub(crate) mod install;
pub(crate) mod policy;
pub(crate) mod release;
pub(crate) mod ui;
pub(crate) mod verify;

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use gpui::{actions, App, Context};
use tracing::{info, warn};

use crate::app_state::AppState;
use check::{Outcome, Source, Staged};
use install::LocationProblem;
use policy::{ForceStep, PromptPolicy};
use release::Version;

actions!(
    allele,
    [
        CheckForUpdates,
        CloseUpdateAnswer,
        QuitAndUpdate,
        UpdateNow,
        UpdateLater,
        ShowUpdate,
        ConfirmQuitAndUpdate,
        CancelQuitAndUpdate,
        OpenReleaseNotes
    ]
);

/// The update channel CI stamped in at compile time. `None` in every local
/// build, which keeps the updater off.
const CHANNEL: Option<&str> = option_env!("ALLELE_UPDATE_CHANNEL");

/// Debug builds only: a local zip to update from (see the module docs).
pub(crate) const TEST_ZIP_ENV: &str = "ALLELE_UPDATE_TEST_ZIP";

/// Debug builds with [`TEST_ZIP_ENV`] only: once the test zip is staged, act
/// as if the user chose `update-now` (Update now) or `quit` (⌘Q), so the
/// swap can be exercised without clicking.
pub(crate) const TEST_AUTO_ENV: &str = "ALLELE_UPDATE_TEST_AUTO";

/// How often to check GitHub.
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);

/// How often the updater looks at session state and whether a check is due.
const TICK: Duration = Duration::from_secs(1);

/// Shown when the staged update has gone or failed its check just before
/// quitting to install it (DEV-1498).
pub(crate) const REDOWNLOADING: &str =
    "The downloaded update is no longer available. Downloading it again\u{2026}";

/// Why the updater is off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Off {
    /// No update channel was stamped in: a local build.
    Development,
    /// Not running from an `.app` bundle.
    NoBundle,
    /// The running bundle is not signed by our team.
    NotTeamSigned,
    /// Running from somewhere Allele cannot replace itself.
    Location(LocationProblem),
}

/// Whether the updater is on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum Gate {
    /// Not decided yet (the signature check runs off the main thread).
    #[default]
    Pending,
    On {
        source: Source,
        /// The installed bundle the helper replaces.
        bundle: PathBuf,
    },
    Off(Off),
}

/// The last check's result, for Settings.
#[derive(Debug, Clone, PartialEq, Eq)]
enum LastResult {
    UpToDate,
    Incomplete(Version),
    Failed(String),
}

/// The updater's state, held on `AppState`.
#[derive(Debug, Default)]
pub(crate) struct Updater {
    gate: Gate,
    checking: bool,
    check_requested: bool,
    last_check: Option<SystemTime>,
    last_check_at: Option<Instant>,
    last_result: Option<LastResult>,
    staged: Option<Staged>,
    prompt: PromptPolicy,
    /// Busy sessions at the last tick.
    busy: usize,
    /// "Quit and update" is waiting for a yes to interrupt busy sessions.
    confirming: bool,
    /// Relaunch after the swap: set by "Update now" and "Quit and update",
    /// not by a plain ⌘Q.
    relaunch: bool,
    /// The staged app is being checked before quitting to install it.
    preparing: bool,
    /// Why the last install failed, recorded by the previous run.
    last_failure: Option<String>,
    /// A note for the user while the update is downloaded again.
    notice: Option<String>,
    /// The user chose "Check for Updates…" and has not closed the answer.
    /// Checks Allele starts by itself say nothing.
    asked: bool,
}

/// What to start as Allele quits.
#[derive(Debug)]
enum QuitPlan {
    Nothing,
    Swap(install::SwapRequest),
    /// An update quit with nothing to install: reopen the installed app.
    RelaunchOnly(PathBuf),
}

impl Updater {
    pub(crate) fn staged_version(&self) -> Option<Version> {
        self.staged.as_ref().map(|s| s.version)
    }

    pub(crate) fn is_staged(&self) -> bool {
        self.staged.is_some()
    }

    /// Whether the "Update now?" prompt is showing.
    pub(crate) fn prompt_visible(&self) -> bool {
        !self.confirming && self.prompt.should_show(self.is_staged(), self.busy)
    }

    /// Whether the "N sessions will be interrupted" confirmation is showing.
    pub(crate) fn confirming(&self) -> bool {
        self.confirming && self.is_staged()
    }

    pub(crate) fn busy(&self) -> usize {
        self.busy
    }

    /// Why the last install failed, if the previous run recorded it.
    pub(crate) fn last_failure(&self) -> Option<&str> {
        self.last_failure.as_deref()
    }

    /// A note to show while nothing is staged, e.g. [`REDOWNLOADING`].
    pub(crate) fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// This build's update cache: a release build's own, never a test one.
    fn cache_root(&self) -> Option<PathBuf> {
        match &self.gate {
            Gate::On { source, .. } => check::cache_root(source),
            _ => None,
        }
    }

    /// The staged app failed its check before quitting: forget it, say so,
    /// and check again straight away. Allele stays open.
    fn redownload(&mut self, why: &str) {
        warn!("update: not installing, {why}; downloading it again");
        self.staged = None;
        self.confirming = false;
        self.relaunch = false;
        self.notice = Some(REDOWNLOADING.to_string());
        self.request_check();
    }

    /// Where the "Release notes" link goes.
    pub(crate) fn release_url(&self) -> String {
        self.staged
            .as_ref()
            .map(|s| s.release_url.clone())
            .unwrap_or_else(release::releases_page)
    }

    /// Whether the updater is off because of where Allele is installed.
    pub(crate) fn location_problem(&self) -> Option<&LocationProblem> {
        match &self.gate {
            Gate::Off(Off::Location(p)) => Some(p),
            _ => None,
        }
    }

    pub(crate) fn can_check(&self) -> bool {
        matches!(self.gate, Gate::On { .. }) && !self.checking
    }

    /// Ask for a check on the next tick (Settings → Check for updates).
    pub(crate) fn request_check(&mut self) {
        if matches!(self.gate, Gate::On { .. }) {
            self.check_requested = true;
        }
    }

    /// "Check for Updates…" (DEV-1976): offer an update that is ready, or
    /// check and show the answer in the main window.
    fn ask(&mut self) {
        if self.is_staged() {
            self.offer();
        } else {
            self.asked = true;
            self.request_check();
        }
    }

    /// Show the staged update: the prompt when nothing is busy, else the
    /// Quit and update confirmation.
    fn offer(&mut self) {
        self.confirming = self.busy > 0;
        if self.busy == 0 {
            self.prompt.unsnooze();
        }
    }

    /// The answer to "Check for Updates…", and whether it is final.
    pub(crate) fn answer(&self) -> Option<(String, bool)> {
        let settled = !self.is_checking() && self.gate != Gate::Pending;
        (self.asked && !self.is_staged()).then(|| (self.status_line(), settled))
    }

    /// Checking, or about to on the next tick.
    fn is_checking(&self) -> bool {
        self.checking || self.check_requested
    }

    pub(crate) fn last_check(&self) -> Option<SystemTime> {
        self.last_check
    }

    fn check_is_due(&self, now: Instant) -> bool {
        matches!(self.gate, Gate::On { .. })
            && !self.checking
            && (self.check_requested
                || self
                    .last_check_at
                    .is_none_or(|t| now.saturating_duration_since(t) >= CHECK_EVERY))
    }

    /// One line on what the updater is doing, for Settings.
    pub(crate) fn status_line(&self) -> String {
        match &self.gate {
            Gate::Pending => return "Checking whether this copy can update itself\u{2026}".into(),
            Gate::Off(Off::Development) => {
                return "Updates are off in development builds.".into();
            }
            Gate::Off(Off::NoBundle) => {
                return "Updates are off: Allele is not running from an app bundle.".into();
            }
            Gate::Off(Off::NotTeamSigned) => {
                return "Updates are off: this copy is not signed by Deverge.".into();
            }
            Gate::Off(Off::Location(_)) => return ui::MOVE_TO_APPLICATIONS.into(),
            Gate::On { .. } => {}
        }
        if let Some(notice) = &self.notice {
            return notice.clone();
        }
        if self.is_checking() {
            return "Checking for updates\u{2026}".into();
        }
        if let Some(v) = self.staged_version() {
            return format!("Allele v{v} is ready. It installs when you quit.");
        }
        match &self.last_result {
            None => "Not checked yet.".into(),
            Some(LastResult::UpToDate) => "Allele is up to date.".into(),
            Some(LastResult::Incomplete(v)) => {
                format!("v{v} is still being published. It downloads on the next check.")
            }
            Some(LastResult::Failed(why)) => format!("The last check failed: {why}"),
        }
    }

    /// Fold in a check's result. Returns whether the staged update changed.
    fn apply(&mut self, outcome: Outcome) -> bool {
        self.checking = false;
        self.notice = None;
        self.last_check = Some(SystemTime::now());
        self.last_check_at = Some(Instant::now());
        match outcome {
            Outcome::Staged(staged) => {
                self.staged = Some(staged);
                self.last_result = None;
                if std::mem::take(&mut self.asked) {
                    self.offer();
                }
                return true;
            }
            Outcome::AlreadyStaged => self.last_result = None,
            Outcome::UpToDate => self.last_result = Some(LastResult::UpToDate),
            Outcome::Incomplete(v) => self.last_result = Some(LastResult::Incomplete(v)),
            // A failed check keeps whatever is already staged: it was verified.
            Outcome::Failed(why) => self.last_result = Some(LastResult::Failed(why)),
        }
        false
    }

    /// What to start as Allele quits: the helper when an update is staged,
    /// or, for an update quit that has nothing to install, a plain relaunch.
    fn quit_plan(&self) -> QuitPlan {
        let Gate::On { bundle, .. } = &self.gate else {
            return QuitPlan::Nothing;
        };
        let relaunch_only = || {
            if self.relaunch {
                QuitPlan::RelaunchOnly(bundle.clone())
            } else {
                QuitPlan::Nothing
            }
        };
        let (Some(staged), Some(root)) = (self.staged.as_ref(), self.cache_root()) else {
            return relaunch_only();
        };
        let log = crate::paths::logs_dir()
            .filter(|d| d.is_dir())
            .unwrap_or_else(|| root.clone())
            .join("update.log");
        QuitPlan::Swap(install::SwapRequest {
            pid: std::process::id(),
            target: bundle.clone(),
            staged: staged.app.clone(),
            relaunch: self.relaunch,
            script: root.join("apply-update.sh"),
            failure: root.join(check::FAILURE_FILE),
            log,
        })
    }
}

/// Decide whether the updater is on. Blocking: runs `codesign`.
fn decide_gate() -> Gate {
    let test_zip = cfg!(debug_assertions)
        .then(|| std::env::var_os(TEST_ZIP_ENV))
        .flatten()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let source = match (test_zip, CHANNEL) {
        (Some(zip), _) => Source::LocalZip(zip),
        (None, Some(_)) => Source::GitHub,
        (None, None) => return Gate::Off(Off::Development),
    };
    let Some(bundle) = std::env::current_exe()
        .ok()
        .and_then(|exe| install::bundle_of(&exe))
    else {
        return Gate::Off(Off::NoBundle);
    };
    if source == Source::GitHub {
        if let Err(e) = verify::codesign_verify(&bundle, Some(&verify::requirement())) {
            info!("update: off, {e}");
            return Gate::Off(Off::NotTeamSigned);
        }
    }
    if let Some(problem) = install::location_problem(&bundle, install::is_writable(&bundle)) {
        info!(
            "update: off, cannot replace {} ({problem:?})",
            bundle.display()
        );
        return Gate::Off(Off::Location(problem));
    }
    Gate::On { source, bundle }
}

/// Start the updater for the life of the app. Called once at launch, at
/// `App` scope: one updater per process however many workspace windows are
/// open (DEV-1506).
pub(crate) fn spawn(cx: &mut App) {
    // Install on quit: every quit path ends in `App::shutdown`, which runs
    // these observers. The helper is started synchronously; the observer's
    // future has nothing left to do.
    cx.on_app_quit(|cx| {
        let plan = crate::app_services::get(cx).update.borrow().quit_plan();
        match plan {
            QuitPlan::Nothing => {}
            QuitPlan::Swap(req) => match install::spawn_helper(&req) {
                Ok(()) => info!(
                    "update: helper started to install {} over {} (relaunch: {})",
                    req.staged.display(),
                    req.target.display(),
                    req.relaunch
                ),
                Err(e) => {
                    warn!("update: could not start the helper: {e}");
                    if let Some(dir) = req.failure.parent() {
                        check::record_failure(dir, &format!("the installer did not start: {e}"));
                    }
                    // An update attempt never leaves Allele closed.
                    if req.relaunch {
                        relaunch(&req.target);
                    }
                }
            },
            QuitPlan::RelaunchOnly(bundle) => relaunch(&bundle),
        }
        async {}
    })
    .detach();

    cx.spawn(async move |cx| {
        let (gate, failure) = cx
            .background_executor()
            .spawn(async move {
                let gate = decide_gate();
                let failure = match &gate {
                    Gate::On { source, .. } => {
                        check::cache_root(source).and_then(|root| check::take_failure(&root))
                    }
                    _ => None,
                };
                (gate, failure)
            })
            .await;
        info!("update: {gate:?} (channel {CHANNEL:?})");
        if let Some(why) = &failure {
            warn!("update: the last install failed: {why}");
        }
        cx.update(|cx| {
            {
                let mut u = crate::app_services::get(cx).update.borrow_mut();
                u.gate = gate;
                u.last_failure = failure;
            }
            refresh_windows(cx);
        });
        loop {
            cx.background_executor().timer(TICK).await;
            let Some((source, current, staged)) = cx.update(tick) else {
                continue;
            };
            let outcome = cx
                .background_executor()
                .spawn(async move { check::run(&source, current, staged) })
                .await;
            let staged_now = cx.update(|cx| {
                let applied = crate::app_services::get(cx)
                    .update
                    .borrow_mut()
                    .apply(outcome);
                if applied {
                    crate::mac_menu::set_menus(cx, true);
                }
                refresh_windows(cx);
                applied
            });
            if staged_now {
                if let Some(lead) = cx.update(crate::open_windows::lead) {
                    let _ = lead.update(cx, |state: &mut AppState, cx| test_auto(state, cx));
                }
            }
        }
    })
    .detach();
}

/// Redraw every workspace window and its Settings window, whose General
/// pane shows the updater's status.
fn refresh_windows(cx: &mut App) {
    for window in crate::open_windows::states(cx) {
        let _ = window.update(cx, |state: &mut AppState, cx| {
            refresh_settings_window(state, cx);
            cx.notify();
        });
    }
}

/// One tick: track busy sessions for the prompt, and start a check when one
/// is due. Returns the check to run off the main thread. Busy counts every
/// open window's sessions: an update quits all of them.
fn tick(cx: &mut App) -> Option<(Source, Version, Option<Version>)> {
    let mut statuses = Vec::new();
    for window in crate::open_windows::states(cx) {
        if let Some(state) = window.upgrade() {
            statuses.extend(
                state
                    .read(cx)
                    .projects
                    .iter()
                    .flat_map(|p| &p.sessions)
                    .map(|s| s.status),
            );
        }
    }
    let busy = policy::busy_count(statuses);
    let now = Instant::now();
    let shared = crate::app_services::get(cx).update.clone();
    let mut u = shared.borrow_mut();
    let shown = (u.prompt_visible(), u.confirming(), u.busy);
    u.busy = busy;
    u.prompt.observe(busy, now);
    let changed = shown != (u.prompt_visible(), u.confirming(), u.busy);
    let job = (|| {
        if !u.check_is_due(now) {
            return None;
        }
        let Gate::On { source, .. } = &u.gate else {
            return None;
        };
        let source = source.clone();
        let current = Version::current()?;
        u.checking = true;
        u.check_requested = false;
        let staged = u.staged_version();
        Some((source, current, staged))
    })();
    drop(u);
    if changed || job.is_some() {
        refresh_windows(cx);
    }
    job
}

/// Redraw the Settings window, whose General pane shows the updater's status.
fn refresh_settings_window(state: &AppState, cx: &mut App) {
    if let Some(window) = state.settings_window {
        window.update(cx, |_, _, cx| cx.notify()).ok();
    }
}

/// The debug-only [`TEST_AUTO_ENV`] hook. Does nothing unless the update came
/// from a local test zip, which only a debug build accepts.
fn test_auto(state: &mut AppState, cx: &mut Context<AppState>) {
    let local = matches!(
        state.update.borrow_mut().gate,
        Gate::On {
            source: Source::LocalZip(_),
            ..
        }
    );
    if !cfg!(debug_assertions) || !local {
        return;
    }
    match std::env::var(TEST_AUTO_ENV).as_deref() {
        Ok("update-now") => {
            info!("update: {TEST_AUTO_ENV}=update-now");
            quit_and_update(state, cx);
        }
        Ok("update-now-after-10s") => {
            // Time to tamper with the staged app first (DEV-1498 tests).
            info!("update: {TEST_AUTO_ENV}=update-now-after-10s");
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_secs(10))
                    .await;
                this.update(cx, quit_and_update).ok();
            })
            .detach();
        }
        Ok("quit") => {
            info!("update: {TEST_AUTO_ENV}=quit");
            cx.defer(|cx| cx.dispatch_action(&crate::Quit));
        }
        Ok("confirm") => {
            info!("update: {TEST_AUTO_ENV}=confirm");
            state.update.borrow_mut().confirming = true;
        }
        _ => {}
    }
}

/// Reopen `bundle` once this process exits.
fn relaunch(bundle: &std::path::Path) {
    match install::spawn_relaunch(std::process::id(), bundle) {
        Ok(()) => info!("update: will reopen {} after quitting", bundle.display()),
        Err(e) => warn!("update: could not arrange the relaunch: {e}"),
    }
}

/// "Update now", "Quit and update" and the confirmation's button: check the
/// staged app is still there and still signed, then quit to install it. If it
/// is not, stay open and download it again (DEV-1498).
fn begin_update_quit(state: &mut AppState, cx: &mut Context<AppState>) {
    if state.update.borrow_mut().preparing {
        return;
    }
    let Some(app) = state
        .update
        .borrow_mut()
        .staged
        .as_ref()
        .map(|s| s.app.clone())
    else {
        return;
    };
    let requirement = match &state.update.borrow_mut().gate {
        Gate::On {
            source: Source::GitHub,
            ..
        } => Some(verify::requirement()),
        _ => None,
    };
    state.update.borrow_mut().preparing = true;
    cx.spawn(async move |this, cx| {
        let result = cx
            .background_executor()
            .spawn(async move {
                check::check_staged(&app, |app| {
                    verify::codesign_verify(app, requirement.as_deref())
                })
            })
            .await;
        this.update(cx, |state: &mut AppState, cx| {
            state.update.borrow_mut().preparing = false;
            match result {
                Ok(()) => quit_for_update(state, cx),
                Err(why) => {
                    state.update.borrow_mut().redownload(&why);
                    crate::mac_menu::set_menus(cx, false);
                    refresh_settings_window(state, cx);
                    cx.notify();
                }
            }
        })
        .ok();
    })
    .detach();
}

/// Quit so the helper swaps the update in and relaunches. Everything that was
/// open reopens, and a session cut off mid-task is marked interrupted by quit,
/// as after any quit.
fn quit_for_update(state: &mut AppState, cx: &mut Context<AppState>) {
    state.update.borrow_mut().confirming = false;
    state.update.borrow_mut().relaunch = true;
    // Reopen regardless of the quit banner's tick: the confirmation promised
    // the sessions resume after the update.
    state.record_quit_reopening(true);
    state.flush_persistence_blocking();
    // Every workspace open now opens again after the relaunch (DEV-1507).
    let mut open = vec![(state.reopen_entry().0, true)];
    for other in crate::open_windows::others(cx) {
        other.update(cx, |other, _cx| {
            other.record_quit_reopening(true);
            other.flush_persistence_blocking();
            open.push((other.reopen_entry().0, true));
        });
    }
    crate::workspace_ui::closing::remember(crate::workspace_ui::closing::to_reopen(open));
    crate::dispatch::server::cleanup();
    cx.quit();
}

/// "Quit and update" and "Update now": straight away when nothing is busy,
/// otherwise after a confirmation.
fn quit_and_update(state: &mut AppState, cx: &mut Context<AppState>) {
    if !state.update.borrow_mut().is_staged() {
        return;
    }
    let busy = state.update.borrow_mut().busy;
    match policy::force_step(busy) {
        ForceStep::QuitNow => begin_update_quit(state, cx),
        ForceStep::Confirm(_) => {
            state.update.borrow_mut().confirming = true;
            cx.notify();
        }
    }
}

/// Register the updater's App-scope action handlers. Called once at launch.
///
/// Each runs in the workspace window in front (DEV-1506); the updater's state
/// is the process's, so any window will do.
pub(crate) fn register_actions(cx: &mut App) {
    type Handler = fn(&mut AppState, &mut Context<AppState>);
    let run = move |f: Handler| {
        move |cx: &mut App| {
            if let Some(handle) = crate::open_windows::active(cx) {
                handle.update(cx, f).ok();
            }
        }
    };
    let quit = run(quit_and_update);
    App::on_action::<QuitAndUpdate>(cx, move |_, cx| quit(cx));
    let now = run(quit_and_update);
    App::on_action::<UpdateNow>(cx, move |_, cx| now(cx));
    let confirm = run(begin_update_quit);
    App::on_action::<ConfirmQuitAndUpdate>(cx, move |_, cx| confirm(cx));
    let cancel = run(|state, cx| {
        state.update.borrow_mut().confirming = false;
        cx.notify();
    });
    App::on_action::<CancelQuitAndUpdate>(cx, move |_, cx| cancel(cx));
    let later = run(|state, cx| {
        state.update.borrow_mut().prompt.later(Instant::now());
        cx.notify();
    });
    App::on_action::<UpdateLater>(cx, move |_, cx| later(cx));
    // The pill: the prompt when nothing is busy, else the Quit and update
    // confirmation.
    let show = run(|state, cx| {
        state.update.borrow_mut().offer();
        cx.notify();
    });
    App::on_action::<ShowUpdate>(cx, move |_, cx| show(cx));
    // Not through `run`: the answer belongs to the process, and shows as soon
    // as there is a workspace window.
    App::on_action::<CheckForUpdates>(cx, |_, cx| {
        crate::app_services::get(cx).update.borrow_mut().ask();
        refresh_windows(cx);
    });
    App::on_action::<CloseUpdateAnswer>(cx, |_, cx| {
        crate::app_services::get(cx).update.borrow_mut().asked = false;
        refresh_windows(cx);
    });
    let notes = run(|state, _cx| {
        state
            .platform
            .shell
            .open_url(&state.update.borrow_mut().release_url());
    });
    App::on_action::<OpenReleaseNotes>(cx, move |_, cx| notes(cx));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on() -> Updater {
        Updater {
            gate: Gate::On {
                source: Source::GitHub,
                bundle: PathBuf::from("/Applications/Allele.app"),
            },
            ..Default::default()
        }
    }

    fn staged(v: &str) -> Staged {
        Staged {
            version: Version::parse(v).unwrap_or_else(|| panic!("{v}")),
            app: PathBuf::from("/cache/Allele.app"),
            release_url: "https://example/r".into(),
        }
    }

    #[test]
    fn a_development_build_is_off_and_never_checks() {
        // `cargo test` builds without ALLELE_UPDATE_CHANNEL, like every
        // local build, and without the test zip variable.
        if std::env::var_os(TEST_ZIP_ENV).is_none() {
            assert_eq!(CHANNEL, None);
            assert_eq!(decide_gate(), Gate::Off(Off::Development));
        }
        let mut u = Updater {
            gate: Gate::Off(Off::Development),
            ..Default::default()
        };
        u.request_check();
        assert!(!u.check_is_due(Instant::now()));
        assert_eq!(u.status_line(), "Updates are off in development builds.");
    }

    #[test]
    fn checks_run_at_launch_then_every_six_hours() {
        let mut u = on();
        let t0 = Instant::now();
        assert!(u.check_is_due(t0), "first tick checks");
        u.last_check_at = Some(t0);
        assert!(!u.check_is_due(t0 + Duration::from_secs(5 * 3600)));
        assert!(u.check_is_due(t0 + CHECK_EVERY));
        u.request_check();
        assert!(u.check_is_due(t0), "Check for updates checks now");
        u.checking = true;
        assert!(!u.check_is_due(t0 + CHECK_EVERY), "one check at a time");
    }

    #[test]
    fn a_staged_update_survives_a_later_failed_check() {
        let mut u = on();
        assert!(u.apply(Outcome::Staged(staged("0.12.0"))));
        assert!(!u.apply(Outcome::Failed("offline".into())));
        assert_eq!(
            u.staged_version().map(|v| v.to_string()).as_deref(),
            Some("0.12.0")
        );
        assert_eq!(
            u.status_line(),
            "Allele v0.12.0 is ready. It installs when you quit."
        );
    }

    #[test]
    fn asking_shows_the_answer_and_an_automatic_check_does_not() {
        let mut u = on();
        u.apply(Outcome::UpToDate);
        assert_eq!(u.answer(), None, "nobody asked");

        u.ask();
        // Not the previous check's result while the new one is on its way.
        let checking = "Checking for updates\u{2026}".to_string();
        assert_eq!(u.answer(), Some((checking.clone(), false)));
        (u.check_requested, u.checking) = (false, true);
        assert_eq!(u.answer(), Some((checking, false)));

        u.apply(Outcome::UpToDate);
        assert_eq!(u.answer(), Some(("Allele is up to date.".into(), true)));
        u.apply(Outcome::Failed("no network".into()));
        let failed = "The last check failed: no network".to_string();
        assert_eq!(u.answer(), Some((failed, true)));
    }

    #[test]
    fn asking_says_why_a_copy_cannot_update() {
        let mut u = Updater {
            gate: Gate::Off(Off::Development),
            ..Default::default()
        };
        u.ask();
        let why = "Updates are off in development builds.".to_string();
        assert_eq!(u.answer(), Some((why, true)));
    }

    #[test]
    fn asking_offers_an_update_even_after_later() {
        let mut u = on();
        u.ask();
        u.apply(Outcome::Staged(staged("9.9.9")));
        assert!(u.prompt_visible(), "found by the check");
        assert_eq!(u.answer(), None, "the prompt is the answer");

        u.prompt.later(Instant::now());
        assert!(!u.prompt_visible());
        u.ask();
        assert!(u.prompt_visible(), "asked again");

        u.busy = 2;
        u.ask();
        assert!(u.confirming(), "asks before interrupting sessions");
    }

    #[test]
    fn an_update_found_while_sessions_work_is_still_offered() {
        let mut u = on();
        u.busy = 2;
        u.ask();
        u.apply(Outcome::Staged(staged("9.9.9")));
        assert!(u.confirming());
    }

    #[test]
    fn an_update_found_by_itself_never_asks_to_interrupt() {
        let mut u = on();
        u.busy = 2;
        u.apply(Outcome::Staged(staged("9.9.9")));
        assert!(!u.confirming());
    }

    #[test]
    fn a_failed_check_says_why() {
        let mut u = on();
        u.apply(Outcome::Failed("sha256 mismatch".into()));
        assert_eq!(u.status_line(), "The last check failed: sha256 mismatch");
        assert!(!u.is_staged());
    }

    #[test]
    fn nothing_is_installed_at_quit_without_a_staged_update() {
        assert!(matches!(on().quit_plan(), QuitPlan::Nothing));
        let off = Updater {
            gate: Gate::Off(Off::Development),
            staged: Some(staged("0.12.0")),
            ..Default::default()
        };
        assert!(matches!(off.quit_plan(), QuitPlan::Nothing));
    }

    fn swap(plan: QuitPlan) -> Option<install::SwapRequest> {
        match plan {
            QuitPlan::Swap(req) => Some(req),
            _ => None,
        }
    }

    #[test]
    fn a_plain_quit_installs_without_relaunching() {
        let mut u = on();
        u.apply(Outcome::Staged(staged("0.12.0")));
        let req = swap(u.quit_plan());
        assert_eq!(req.as_ref().map(|r| r.relaunch), Some(false));
        assert_eq!(
            req.as_ref().map(|r| r.target.clone()),
            Some(PathBuf::from("/Applications/Allele.app"))
        );
        // The helper records failures beside the script, in this build's cache.
        let req = req.unwrap_or_else(|| panic!("a swap"));
        assert_eq!(req.failure.parent(), req.script.parent());
        u.relaunch = true;
        assert_eq!(swap(u.quit_plan()).map(|r| r.relaunch), Some(true));
    }

    #[test]
    fn an_update_quit_with_nothing_to_install_still_relaunches() {
        let mut u = on();
        assert!(matches!(u.quit_plan(), QuitPlan::Nothing), "plain quit");
        u.relaunch = true;
        assert!(
            matches!(u.quit_plan(), QuitPlan::RelaunchOnly(ref b) if b == std::path::Path::new("/Applications/Allele.app")),
            "an update quit never leaves Allele closed"
        );
    }

    #[test]
    fn a_vanished_staged_app_keeps_allele_open_and_checks_again() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let mut u = on();
        u.apply(Outcome::Staged(Staged {
            app: dir.path().join("0.12.1/extract/Allele.app"),
            ..staged("0.12.1")
        }));
        u.confirming = true;
        assert!(!u.check_is_due(Instant::now()), "just checked");

        // What `begin_update_quit` does with the pre-quit check's answer.
        let staged_app = u.staged.as_ref().map(|s| s.app.clone()).unwrap_or_default();
        let why = check::check_staged(&staged_app, |_| Ok(()))
            .err()
            .unwrap_or_else(|| panic!("the staged app is gone"));
        u.redownload(&why);

        assert!(!u.relaunch, "did not quit");
        assert!(!u.is_staged());
        assert!(!u.confirming());
        assert!(u.check_is_due(Instant::now()), "checks again now");
        assert_eq!(u.status_line(), REDOWNLOADING);
        assert!(matches!(u.quit_plan(), QuitPlan::Nothing));
        // The next check's result replaces the notice.
        u.apply(Outcome::Staged(staged("0.12.1")));
        assert_eq!(u.notice(), None);
    }

    #[test]
    fn the_prompt_waits_for_idle_and_gives_way_to_the_confirmation() {
        let mut u = on();
        u.apply(Outcome::Staged(staged("0.12.0")));
        assert!(u.prompt_visible());
        u.busy = 1;
        assert!(!u.prompt_visible());
        u.busy = 0;
        u.confirming = true;
        assert!(!u.prompt_visible());
        assert!(u.confirming());
    }

    #[test]
    fn a_misplaced_copy_says_move_to_applications() {
        let u = Updater {
            gate: Gate::Off(Off::Location(LocationProblem::Translocated)),
            ..Default::default()
        };
        assert_eq!(
            u.status_line(),
            "Move Allele to Applications to get updates."
        );
        assert!(u.location_problem().is_some());
    }
}
