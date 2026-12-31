//! OS-abstraction layer. Three traits carve the OS boundary:
//!
//! - [`CloneBackend`] — APFS `clonefile(2)` (macOS) vs recursive
//!   `std::fs::copy` (everywhere else).
//! - [`BrowserIntegration`] — per-session Chrome tab via AppleScript
//!   (macOS) vs a tracing-warning stub.
//! - [`SystemShell`] — `open(1)`, `afplay`, `osascript` display dialog
//!   (macOS) vs portable `xdg-open`/no-op fallbacks.
//! - [`SecretStore`] — the macOS Keychain vs a store that refuses, so a
//!   secret is never quietly written to a file instead (DEV-1159).
//! - [`PowerManagement`] — an IOKit power assertion that keeps the machine
//!   out of idle sleep (macOS) vs a logged no-op (DEV-1156).
//! - [`Presence`] — how long since the keyboard or mouse was used (macOS) vs
//!   "unknown" (DEV-1817).
//! - [`Permissions`] — whether macOS is asking a question, and how busy its
//!   permission checks are (macOS) vs "no question, unknown" (DEV-2077).
//! - [`Vitals`] — how busy the machine is, and the memory and disk it has left
//!   (macOS) vs "unknown" (DEV-1778).
//!
//! Adapters DELEGATE to existing `crate::clone`, `crate::browser`,
//! `crate::hooks` modules rather than duplicating logic. This is
//! deliberate — phase 17 will migrate individual call sites through
//! the trait object; the module boundary stays intact.
//!
//! See ARCHITECTURE.md §3.2 (trait boundary) and §4.1 (global
//! accessor invariant: install before first use).

use std::path::Path;
use std::sync::{Arc, OnceLock};

pub(crate) mod apple;
#[cfg(target_os = "macos")]
pub(crate) mod apple_notifier;
#[cfg(target_os = "macos")]
pub(crate) mod apple_permissions;
#[cfg(target_os = "macos")]
pub(crate) mod apple_power;
#[cfg(target_os = "macos")]
pub(crate) mod apple_presence;
#[cfg(target_os = "macos")]
pub(crate) mod apple_vitals;
mod one_at_a_time;
pub(crate) mod stand_in;
pub(crate) mod unsupported;

/// APFS-style directory clone. macOS uses `clonefile(2)` for
/// near-instant, zero-disk-cost copy-on-write snapshots; fallback
/// impls fall back to `std::fs::copy`.
#[allow(dead_code)] // methods adopted incrementally in phase 17 call-site migration
pub(crate) trait CloneBackend: Send + Sync {
    /// Clone `src` to `dst` (which must not exist). Errors are
    /// returned as `AlleleError::Clone` regardless of backend.
    fn clone_dir(&self, src: &Path, dst: &Path) -> crate::errors::Result<()>;

    /// True if this backend offers copy-on-write semantics (i.e. the
    /// clone is structurally cheap and shares storage until mutation).
    fn supports_cow(&self) -> bool;

    /// Short identifier used in diagnostics ("apfs-clonefile",
    /// "recursive-copy", etc.).
    fn name(&self) -> &'static str;
}

/// External browser (Chrome) tab management. On macOS this drives
/// the user's real Chrome via AppleScript; elsewhere the trait
/// emits a tracing warning so missing functionality is discoverable.
#[allow(dead_code)] // methods adopted incrementally in phase 17 call-site migration
pub(crate) trait BrowserIntegration: Send + Sync {
    /// True if the supported browser process is currently running.
    fn is_running(&self) -> bool;

    /// Create a new tab at `url`. Returns the new tab's stable id, or
    /// `None` if the browser is unavailable or scripting failed.
    fn create_tab(&self, url: &str) -> Option<i64>;

    /// Activate the tab with `id`. Returns true on success.
    fn activate_tab(&self, id: i64) -> bool;

    /// Navigate the tab with `id` to `url`. Returns true on success.
    fn navigate_tab(&self, id: i64, url: &str) -> bool;

    /// Close the tab with `id`. Returns true on success.
    fn close_tab(&self, id: i64) -> bool;
}

/// Shell-level OS interactions: opening URLs in the user's default
/// browser, revealing files in the file manager, playing sounds, and
/// showing fatal startup dialogs.
#[allow(dead_code)] // methods adopted incrementally in phase 17 call-site migration
pub(crate) trait SystemShell: Send + Sync {
    /// Open `url` in the user's configured default browser.
    fn open_url(&self, url: &str);

    /// Reveal `path` in the OS file manager (Finder on macOS).
    fn reveal_in_files(&self, path: &Path);

    /// Play a system sound given its name or path. On macOS this
    /// expects a filesystem path understood by `afplay`. Silent while the
    /// last sound still plays (DEV-2065).
    fn play_sound(&self, sound: &str);

    /// Show a blocking fatal-error dialog with a stop icon. Returns
    /// once the user dismisses it. Used for startup errors that must
    /// block before the caller exits the process.
    fn show_fatal_dialog(&self, title: &str, body: &str);

    /// The user-facing name of this computer (macOS: *System Settings →
    /// General → Sharing*, read with `scutil --get ComputerName`). `None`
    /// when the OS will not say. Used as the default machine name (DEV-1159).
    fn computer_name(&self) -> Option<String>;
}

/// Small secrets kept by the OS rather than on disk: the macOS Keychain.
///
/// Items are addressed by `(service, account)`, the Keychain's own generic-
/// password key. Implementations must never fall back to a file: a platform
/// without a secure store returns [`crate::errors::AlleleError::PlatformUnsupported`].
pub(crate) trait SecretStore: Send + Sync {
    /// The secret stored at `(service, account)`, or `None` if there is none.
    fn load(&self, service: &str, account: &str) -> crate::errors::Result<Option<Vec<u8>>>;

    /// Store `secret` at `(service, account)`, replacing any previous value.
    fn store(&self, service: &str, account: &str, secret: &[u8]) -> crate::errors::Result<()>;
}

/// Keeping the machine awake while work is running (DEV-1156).
///
/// The adapter owns the assertion it holds, so callers only ever say what
/// they want — awake or not — and never juggle an OS handle. Both methods
/// are idempotent: asking for the state already in force does nothing, which
/// is what lets a poller call [`Self::set_prevent_idle_sleep`] every tick.
pub(crate) trait PowerManagement: Send + Sync {
    /// Hold (`true`) or release (`false`) an assertion that prevents *idle
    /// system* sleep. The display is still free to sleep on its own schedule.
    fn set_prevent_idle_sleep(&self, prevent: bool) -> crate::errors::Result<()>;

    /// True while this adapter holds an assertion.
    #[allow(dead_code)] // read by tests and diagnostics
    fn is_preventing_idle_sleep(&self) -> bool;
}

/// One notification to show (DEV-1191). `target` is opaque here: it comes back
/// through [`Notifier::start`]'s callback when the notification is clicked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Notification {
    pub(crate) title: String,
    pub(crate) subtitle: String,
    pub(crate) body: String,
    /// Notifications with the same thread are stacked together.
    pub(crate) thread: String,
    pub(crate) target: String,
}

/// Called with a clicked notification's target, on any thread.
pub(crate) type NotificationClick = Box<dyn Fn(String) + Send + Sync>;

/// Whether the OS will show Allele's notifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum NotificationPermission {
    /// Not asked yet, or not answered yet.
    Unknown = 0,
    Allowed = 1,
    Denied = 2,
    /// This build cannot post any (no app bundle, or no adapter).
    Unavailable = 3,
}

impl NotificationPermission {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Allowed,
            2 => Self::Denied,
            3 => Self::Unavailable,
            _ => Self::Unknown,
        }
    }
}

/// Notifications shown by the OS as Allele's own.
pub(crate) trait Notifier: Send + Sync {
    /// Start receiving clicks. Call once, before launch finishes.
    fn start(&self, on_click: NotificationClick);

    /// Ask the user to allow notifications. The OS asks once; later calls
    /// only learn the answer.
    fn request_permission(&self);

    /// Re-read the permission, which the user can change in System Settings.
    /// [`Self::permission`] has the answer shortly after.
    fn refresh_permission(&self);

    /// The permission as last read.
    fn permission(&self) -> NotificationPermission;

    /// Show a notification, if allowed. Never blocks.
    fn post(&self, notification: Notification);
}

/// Whether anyone is using this machine (DEV-1817).
pub(crate) trait Presence: Send + Sync {
    /// Time since the last key press, click or mouse move in any app, or
    /// `None` if the OS does not say.
    fn idle_for(&self) -> Option<std::time::Duration>;
}

/// The OS's own permission questions and checks (DEV-2077). Both calls can take
/// a while: never on the foreground thread.
pub(crate) trait Permissions: Send + Sync {
    /// Whether a question of the OS itself waits for an answer.
    fn question_open(&self) -> bool;

    /// How many permission checks the OS made in the last `span`, or `None`
    /// if it does not say.
    fn checks_in_last(&self, span: std::time::Duration) -> Option<usize>;
}

/// The processor's counters since the machine started, over all cores. They wrap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CpuTicks {
    pub(crate) busy: u32,
    pub(crate) idle: u32,
}

/// How short the machine is of memory, in the OS's own words.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Memory {
    Normal,
    Warning,
    Critical,
}

/// How busy the machine is, and what it has left (DEV-1778). `None` for what
/// the OS does not say.
pub(crate) trait Vitals: Send + Sync {
    fn cpu_ticks(&self) -> Option<CpuTicks>;

    /// The five-minute load average.
    fn load(&self) -> Option<f64>;

    fn memory(&self) -> Option<Memory>;

    /// Bytes free on the volume that holds `path`, which need not exist yet.
    fn free_disk(&self, path: &Path) -> Option<u64>;
}

/// Bundle of trait objects representing the current platform's
/// adapters. Stored once globally via [`Platform::install_global`];
/// subsystems get cheap `Arc` clones to pass into background tasks.
pub(crate) struct Platform {
    #[allow(dead_code)] // held for phase-17 migration
    pub(crate) clone: Arc<dyn CloneBackend>,
    #[allow(dead_code)] // held for phase-17 migration
    pub(crate) browser: Arc<dyn BrowserIntegration>,
    pub(crate) shell: Arc<dyn SystemShell>,
    pub(crate) secrets: Arc<dyn SecretStore>,
    pub(crate) power: Arc<dyn PowerManagement>,
    pub(crate) notifier: Arc<dyn Notifier>,
    pub(crate) presence: Arc<dyn Presence>,
    pub(crate) permissions: Arc<dyn Permissions>,
    pub(crate) vitals: Arc<dyn Vitals>,
}

impl Platform {
    /// Construct the platform bundle for the current `target_os`.
    /// Pure — no globals touched. Call [`Self::install_global`] to
    /// make it discoverable via [`global`].
    pub(crate) fn detect() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self {
                clone: Arc::new(apple::AppleCloneBackend),
                browser: Arc::new(apple::AppleBrowser),
                shell: Arc::new(apple::AppleShell::default()),
                secrets: Arc::new(apple::AppleKeychain),
                power: Arc::new(apple_power::ApplePower::default()),
                notifier: Arc::new(apple_notifier::AppleNotifier::default()),
                presence: Arc::new(apple_presence::ApplePresence),
                permissions: Arc::new(apple_permissions::ApplePermissions),
                vitals: Arc::new(apple_vitals::AppleVitals),
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            Self {
                clone: Arc::new(unsupported::FullCopyCloneBackend),
                browser: Arc::new(unsupported::UnsupportedBrowser),
                shell: Arc::new(unsupported::PortableSystemShell),
                secrets: Arc::new(unsupported::NoSecretStore),
                power: Arc::new(unsupported::UnsupportedPower::default()),
                notifier: Arc::new(unsupported::NoNotifier),
                presence: Arc::new(unsupported::NoPresence),
                permissions: Arc::new(unsupported::NoPermissions),
                vitals: Arc::new(unsupported::NoVitals),
            }
        }
    }

    /// The bundle a test window gets: no sound, nothing opened, nobody at the
    /// Mac, so alerts go out (DEV-2064), and an empty secret store. A test that
    /// reached the real Keychain would read this Mac's own identity, and wait
    /// for as long as macOS asks the person at it for permission.
    #[cfg(test)]
    pub(crate) fn for_tests() -> Self {
        Self {
            shell: Arc::new(stand_in::NotedShell::default()),
            presence: Arc::new(stand_in::Idle(None)),
            secrets: Arc::new(stand_in::MemoryStore::default()),
            ..Self::detect()
        }
    }

    /// Store this bundle in the process-wide [`OnceLock`] so call
    /// sites that don't have an `AppState` handle (panic hooks,
    /// early startup error paths) can still reach the platform via
    /// [`global`]. Returns a freshly Arc-cloned bundle so the caller
    /// can also keep its own handle — callers typically stash the
    /// returned value on `AppState.platform`.
    ///
    /// Idempotent: subsequent calls silently drop — the first win.
    pub(crate) fn install_global(self) -> Self {
        let copy = self.clone_arcs();
        let _ = PLATFORM.set(copy);
        self
    }

    /// Clone the contained `Arc`s — not `Clone` on `Platform` itself
    /// because trait-object field wrappers don't auto-derive.
    #[allow(dead_code)] // used by install_global + AppState construction
    pub(crate) fn clone_arcs(&self) -> Self {
        Self {
            clone: Arc::clone(&self.clone),
            browser: Arc::clone(&self.browser),
            shell: Arc::clone(&self.shell),
            secrets: Arc::clone(&self.secrets),
            power: Arc::clone(&self.power),
            notifier: Arc::clone(&self.notifier),
            presence: Arc::clone(&self.presence),
            permissions: Arc::clone(&self.permissions),
            vitals: Arc::clone(&self.vitals),
        }
    }
}

static PLATFORM: OnceLock<Platform> = OnceLock::new();

/// Access the process-wide platform bundle installed by
/// [`Platform::install_global`]. Panics with a clear message if
/// called before installation — see ARCHITECTURE.md §4.1.
#[allow(dead_code)] // used by phase-17 migration of panic hook / early-error paths
pub(crate) fn global() -> &'static Platform {
    PLATFORM.get().expect(
        "platform::global() called before Platform::detect().install_global() — \
         see ARCHITECTURE.md §4.1",
    )
}
