//! macOS adapter implementations. Each impl delegates to the
//! pre-existing module that already contains the tested logic —
//! these shims exist purely to satisfy the trait boundary.
//!
//! See [`crate::platform`] module docs for the overall rationale.
//!
//! On non-macOS these types are unused (they live on the
//! `#[cfg(target_os = "macos")]` branch of `Platform::detect`);
//! the crate-level `#[allow(dead_code)]` keeps the build clean
//! when cross-compiling.

#![allow(dead_code)]

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use super::one_at_a_time::OneAtATime;
use crate::errors::{AlleleError, Result};

/// APFS `clonefile(2)` backend.
pub(crate) struct AppleCloneBackend;

impl super::CloneBackend for AppleCloneBackend {
    fn clone_dir(&self, src: &Path, dst: &Path) -> Result<()> {
        use std::ffi::CString;
        if dst.exists() {
            return Err(AlleleError::Clone(format!(
                "clone destination already exists: {}",
                dst.display()
            )));
        }
        let src_cstr = CString::new(src.to_string_lossy().as_bytes())
            .map_err(|e| AlleleError::Clone(format!("src path contains NUL: {e}")))?;
        let dst_cstr = CString::new(dst.to_string_lossy().as_bytes())
            .map_err(|e| AlleleError::Clone(format!("dst path contains NUL: {e}")))?;
        // SAFETY: both CStrings live for the duration of the call.
        let rc = unsafe { libc::clonefile(src_cstr.as_ptr(), dst_cstr.as_ptr(), 0) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EXDEV) {
                return Err(AlleleError::Clone(format!(
                    "cannot clone across volumes: {} -> {} (APFS clonefile(2) \
                     requires same volume)",
                    src.display(),
                    dst.display(),
                )));
            }
            return Err(AlleleError::Clone(format!("clonefile() failed: {err}")));
        }
        Ok(())
    }

    fn supports_cow(&self) -> bool {
        true
    }

    fn name(&self) -> &'static str {
        "apfs-clonefile"
    }
}

/// Chrome-via-AppleScript backend. Delegates to [`crate::browser`].
pub(crate) struct AppleBrowser;

impl super::BrowserIntegration for AppleBrowser {
    fn is_running(&self) -> bool {
        crate::browser::chrome_running()
    }

    fn create_tab(&self, url: &str) -> Option<i64> {
        crate::browser::create_tab(url)
    }

    fn activate_tab(&self, id: i64) -> bool {
        crate::browser::activate_tab(id)
    }

    fn navigate_tab(&self, id: i64, url: &str) -> bool {
        crate::browser::navigate_tab(id, url)
    }

    fn close_tab(&self, id: i64) -> bool {
        crate::browser::close_tab(id)
    }
}

/// `open(1)` / `afplay` / `osascript display dialog` backend.
/// Delegates to [`crate::hooks`] where logic is already implemented.
pub(crate) struct AppleShell {
    sounds: OneAtATime,
}

/// Alert sounds take a second or two. One still playing after this long is
/// stopped.
const LONGEST_SOUND: Duration = Duration::from_secs(30);

impl Default for AppleShell {
    fn default() -> Self {
        Self {
            sounds: OneAtATime::new(LONGEST_SOUND),
        }
    }
}

impl super::SystemShell for AppleShell {
    fn open_url(&self, url: &str) {
        let mut command = Command::new("open");
        command
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Err(e) = crate::proc::spawn_and_reap(command) {
            tracing::warn!("AppleShell::open_url({url}): spawn failed: {e}");
        }
    }

    fn reveal_in_files(&self, path: &Path) {
        let mut command = Command::new("open");
        command
            .arg("-R")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Err(e) = crate::proc::spawn_and_reap(command) {
            tracing::warn!(
                "AppleShell::reveal_in_files({}): spawn failed: {e}",
                path.display()
            );
        }
    }

    fn play_sound(&self, sound: &str) {
        let mut command = Command::new("afplay");
        command
            .arg(sound)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        match self.sounds.start(command) {
            Ok(true) => {}
            Ok(false) => tracing::debug!("{sound} not played: another sound still plays"),
            Err(e) => tracing::warn!("AppleShell::play_sound({sound}): {e}"),
        }
    }

    fn show_fatal_dialog(&self, title: &str, body: &str) {
        crate::hooks::show_fatal_dialog(title, body);
    }

    fn computer_name(&self) -> Option<String> {
        let out = Command::new("scutil")
            .args(["--get", "ComputerName"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (!name.is_empty()).then_some(name)
    }
}

/// The login Keychain, as generic-password items. The trait impl is macOS-only;
/// off macOS `Platform::detect` picks `unsupported::NoSecretStore` instead.
pub(crate) struct AppleKeychain;

/// `errSecItemNotFound` — the Keychain's answer when no item matches.
#[cfg(target_os = "macos")]
const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;

#[cfg(target_os = "macos")]
impl super::SecretStore for AppleKeychain {
    fn load(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>> {
        match security_framework::passwords::get_generic_password(service, account) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(None),
            Err(e) => Err(AlleleError::Other(format!(
                "failed to read {service}/{account} from the Keychain: {e}"
            ))),
        }
    }

    fn store(&self, service: &str, account: &str, secret: &[u8]) -> Result<()> {
        security_framework::passwords::set_generic_password(service, account, secret).map_err(|e| {
            AlleleError::Other(format!(
                "failed to store {service}/{account} in the Keychain: {e}"
            ))
        })
    }
}
