//! Non-macOS fallback adapter implementations.
//!
//! The goal per ARCHITECTURE.md §3.2 is that missing functionality
//! is *discoverable* — call sites that route through these stubs
//! emit a `tracing::warn!` so operators running on unsupported
//! platforms see something in the logs rather than silent no-ops.
//!
//! [`FullCopyCloneBackend`] is the one non-stub adapter: it
//! implements directory cloning via recursive `std::fs::copy`. It
//! is substantially slower and uses real disk space, but it is
//! *correct* — a session clone still works, just without APFS'
//! copy-on-write cost model.
//!
//! On macOS these types are unused (they live on the `#[cfg(not(
//! target_os = "macos"))]` branch of `Platform::detect`); the
//! `#[allow(dead_code)]` annotations keep them from tripping the
//! macOS build's dead-code lint.

#![allow(dead_code)]

use std::fs;
use std::io;
use std::path::Path;

use crate::errors::{AlleleError, Result};

/// Recursive `std::fs::copy` fallback. Used on Linux/Windows where
/// `clonefile(2)` is macOS-only. Correct but slow and non-CoW —
/// every byte of the source is copied.
pub(crate) struct FullCopyCloneBackend;

impl super::CloneBackend for FullCopyCloneBackend {
    fn clone_dir(&self, src: &Path, dst: &Path) -> Result<()> {
        if dst.exists() {
            return Err(AlleleError::Clone(format!(
                "clone destination already exists: {}",
                dst.display()
            )));
        }
        copy_recursive(src, dst).map_err(|e| {
            AlleleError::Clone(format!(
                "recursive copy {} -> {} failed: {e}",
                src.display(),
                dst.display()
            ))
        })
    }

    fn supports_cow(&self) -> bool {
        false
    }

    fn name(&self) -> &'static str {
        "recursive-copy"
    }
}

/// Recursively copy `src` to `dst`. Both regular files and
/// directories are handled; symlinks are followed (matching the
/// semantics of APFS `clonefile(2)` on macOS, which dereferences).
fn copy_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    let meta = fs::metadata(src)?;
    if meta.is_dir() {
        fs::create_dir_all(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            let child_src = entry.path();
            let child_dst = dst.join(entry.file_name());
            copy_recursive(&child_src, &child_dst)?;
        }
        Ok(())
    } else {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(src, dst)?;
        Ok(())
    }
}

/// No-op browser integration with discoverable warnings. Each method
/// logs via `tracing::warn!` before returning the failure value so
/// callers can see what they tried to do in an unsupported environment.
pub(crate) struct UnsupportedBrowser;

impl super::BrowserIntegration for UnsupportedBrowser {
    fn is_running(&self) -> bool {
        false
    }

    fn create_tab(&self, url: &str) -> Option<i64> {
        tracing::warn!("UnsupportedBrowser::create_tab({url}): no browser adapter for this OS");
        None
    }

    fn activate_tab(&self, id: i64) -> bool {
        tracing::warn!("UnsupportedBrowser::activate_tab({id}): no browser adapter for this OS");
        false
    }

    fn navigate_tab(&self, id: i64, url: &str) -> bool {
        tracing::warn!(
            "UnsupportedBrowser::navigate_tab({id}, {url}): no browser adapter for this OS"
        );
        false
    }

    fn close_tab(&self, id: i64) -> bool {
        tracing::warn!("UnsupportedBrowser::close_tab({id}): no browser adapter for this OS");
        false
    }
}

/// No notifications on this OS.
pub(crate) struct NoNotifier;

impl super::Notifier for NoNotifier {
    fn start(&self, _on_click: super::NotificationClick) {}
    fn request_permission(&self) {}
    fn refresh_permission(&self) {}
    fn permission(&self) -> super::NotificationPermission {
        super::NotificationPermission::Unavailable
    }
    fn post(&self, n: super::Notification) {
        tracing::warn!("no notification adapter for this OS: {}", n.title);
    }
}

/// Portable shell integration: `xdg-open` on Linux-like systems
/// when available, `tracing::warn!` stubs otherwise.
pub(crate) struct PortableSystemShell;

impl super::SystemShell for PortableSystemShell {
    fn open_url(&self, url: &str) {
        use std::process::{Command, Stdio};
        let mut command = Command::new("xdg-open");
        command
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Err(e) = crate::proc::spawn_and_reap(command) {
            tracing::warn!("PortableSystemShell::open_url({url}): xdg-open failed: {e}");
        }
    }

    fn reveal_in_files(&self, path: &Path) {
        tracing::warn!(
            "PortableSystemShell::reveal_in_files({}): no file-manager adapter for this OS",
            path.display()
        );
    }

    fn play_sound(&self, sound: &str) {
        tracing::warn!("PortableSystemShell::play_sound({sound}): no audio adapter for this OS");
    }

    fn show_fatal_dialog(&self, title: &str, body: &str) {
        // Last-ditch: log to stderr via tracing at ERROR level.
        // Without a GUI toolkit we can't block on user confirmation.
        tracing::error!("FATAL ({title}): {body} — no dialog adapter for this OS, continuing");
    }

    fn computer_name(&self) -> Option<String> {
        let mut buf = [0u8; 256];
        // SAFETY: `buf` is valid for `buf.len()` bytes; gethostname writes a
        // NUL-terminated name into it, truncating if it is too long.
        let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
        if rc != 0 {
            return None;
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        let name = String::from_utf8_lossy(&buf[..end]).trim().to_string();
        (!name.is_empty()).then_some(name)
    }
}

/// No secure store on this OS. Refuses rather than writing a file, so a
/// secret that must stay out of `~/.allele` never lands there by default.
pub(crate) struct NoSecretStore;

impl super::SecretStore for NoSecretStore {
    fn load(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>> {
        Err(AlleleError::PlatformUnsupported(format!(
            "no secret store for {service}/{account} on this OS"
        )))
    }

    fn store(&self, service: &str, account: &str, _secret: &[u8]) -> Result<()> {
        Err(AlleleError::PlatformUnsupported(format!(
            "no secret store for {service}/{account} on this OS"
        )))
    }
}

/// No power-assertion adapter off macOS. The machine may idle into sleep
/// mid-session; we say so once each time keeping it awake is first asked for,
/// rather than on every poll tick (DEV-1156).
#[derive(Default)]
pub(crate) struct UnsupportedPower {
    wanted: std::sync::atomic::AtomicBool,
}

impl super::PowerManagement for UnsupportedPower {
    fn set_prevent_idle_sleep(&self, prevent: bool) -> Result<()> {
        use std::sync::atomic::Ordering;
        let was = self.wanted.swap(prevent, Ordering::Relaxed);
        if prevent && !was {
            tracing::warn!(
                "UnsupportedPower: no idle-sleep adapter for this OS — \
                 the machine may sleep while sessions are working"
            );
        }
        Ok(())
    }

    fn is_preventing_idle_sleep(&self) -> bool {
        false
    }
}

/// The OS's permission questions are not read here.
pub(crate) struct NoPermissions;

impl super::Permissions for NoPermissions {
    fn question_open(&self) -> bool {
        false
    }
    fn checks_in_last(&self, _span: std::time::Duration) -> Option<usize> {
        None
    }
}

/// No idle counter off macOS, so nobody is assumed to be looking.
pub(crate) struct NoPresence;

impl super::Presence for NoPresence {
    fn idle_for(&self) -> Option<std::time::Duration> {
        None
    }
}
/// Measures nothing.
pub(crate) struct NoVitals;

impl super::Vitals for NoVitals {
    fn cpu_ticks(&self) -> Option<super::CpuTicks> {
        None
    }
    fn load(&self) -> Option<f64> {
        None
    }
    fn memory(&self) -> Option<super::Memory> {
        None
    }
    fn free_disk(&self, _: &Path) -> Option<u64> {
        None
    }
}
