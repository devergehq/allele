//! What macOS's own permission questions are doing (DEV-2077).
//!
//! Reads which programs have windows, and counts lines in the system log.
//! Neither shows a question itself: window titles would, and are not read.

use std::ffi::{c_char, c_void, CStr};
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::Duration;

/// The program that draws macOS's own questions. It runs all the time, and
/// has a window only while it asks. Seen in the log of 28 December 2026: it
/// came to the front with the question and left with the answer.
const ASKER: &str = "/UserNotificationCenter.app/Contents/MacOS/UserNotificationCenter";

/// Reading the log takes about a second, more on a busy Mac.
const LOG_LIMIT: Duration = Duration::from_secs(30);
/// What macOS's `sandboxd` logs each time it asks for a permission.
const CHECK: &str = "request approval";

/// `kCGWindowListOptionAll`: also windows not drawn, as when the display sleeps.
const ALL_WINDOWS: u32 = 0;
/// `kCFNumberSInt32Type`.
const SINT32: isize = 3;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    static kCGWindowOwnerPID: *const c_void;
    fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> *const c_void;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFArrayGetCount(array: *const c_void) -> isize;
    fn CFArrayGetValueAtIndex(array: *const c_void, index: isize) -> *const c_void;
    fn CFDictionaryGetValue(dict: *const c_void, key: *const c_void) -> *const c_void;
    fn CFNumberGetValue(number: *const c_void, kind: isize, out: *mut c_void) -> u8;
    fn CFRelease(cf: *const c_void);
}

pub(crate) struct ApplePermissions;

impl super::Permissions for ApplePermissions {
    fn question_open(&self) -> bool {
        let mut owners = window_owners();
        owners.sort_unstable();
        owners.dedup();
        owners
            .into_iter()
            .any(|pid| program(pid).is_some_and(|path| path.ends_with(ASKER)))
    }

    fn checks_in_last(&self, span: Duration) -> Option<usize> {
        let mut command = Command::new("/usr/bin/log");
        command.args(["show", "--style", "compact", "--last"]);
        command.arg(format!("{}s", span.as_secs()));
        command.arg("--predicate");
        command.arg(format!(
            "process == \"sandboxd\" AND eventMessage == \"{CHECK}\""
        ));
        let text = output_within(command, LOG_LIMIT)?;
        Some(text.lines().filter(|line| line.ends_with(CHECK)).count())
    }
}

/// The process of every window there is, some of them more than once.
fn window_owners() -> Vec<i32> {
    let mut owners = Vec::new();
    // SAFETY: the Copy call returns an array we own, or null. Its entries are
    // dictionaries that live as long as it does, and the owner's process id is
    // always a number in them; every pointer is checked before use.
    unsafe {
        let list = CGWindowListCopyWindowInfo(ALL_WINDOWS, 0);
        if list.is_null() {
            return owners;
        }
        for i in 0..CFArrayGetCount(list) {
            let window = CFArrayGetValueAtIndex(list, i);
            if window.is_null() {
                continue;
            }
            let number = CFDictionaryGetValue(window, kCGWindowOwnerPID);
            let mut pid: i32 = 0;
            if !number.is_null()
                && CFNumberGetValue(number, SINT32, (&mut pid as *mut i32).cast()) != 0
            {
                owners.push(pid);
            }
        }
        CFRelease(list);
    }
    owners
}

fn program(pid: i32) -> Option<String> {
    let mut path = [0 as c_char; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is ours and its size is passed; the call ends the
    // path with a NUL, and the last byte is one already.
    unsafe {
        let n = libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32 - 1);
        (n > 0).then(|| CStr::from_ptr(path.as_ptr()).to_string_lossy().into_owned())
    }
}

/// What `command` prints, or `None` if it fails or takes longer than `limit`,
/// after which it is stopped.
fn output_within(mut command: Command, limit: Duration) -> Option<String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut out = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let read = out.read_to_end(&mut bytes);
        let _ = tx.send(read.map(|_| bytes));
    });
    let Ok(Ok(bytes)) = rx.recv_timeout(limit) else {
        let _ = child.kill();
        // Not waited for here: in a freeze it may take its time to end.
        crate::proc::reap(child);
        return None;
    };
    let status = child.wait().ok()?;
    status
        .success()
        .then(|| String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_is_known_by_its_program() {
        let own = program(std::process::id() as i32).expect("this test has a path");
        let exe = std::env::current_exe().unwrap();
        assert_eq!(
            std::path::Path::new(&own).file_name(),
            exe.file_name(),
            "{own}"
        );
        assert_eq!(program(-1), None);
    }

    /// Prints what this Mac says right now.
    #[test]
    #[ignore = "reads this Mac's windows and log"]
    fn what_this_mac_says() {
        use crate::platform::Permissions as _;
        let started = std::time::Instant::now();
        let open = ApplePermissions.question_open();
        println!("question open: {open}, in {:?}", started.elapsed());
        if !open {
            let checks = ApplePermissions.checks_in_last(Duration::from_secs(10));
            println!("checks in 10 s: {checks:?}, in {:?}", started.elapsed());
            assert!(checks.is_some());
        }
    }

    #[test]
    fn a_command_is_read_whole_and_a_failure_is_no_answer() {
        let sh = |script: &str| {
            let mut c = Command::new("/bin/sh");
            c.args(["-c", script]);
            c
        };
        let limit = Duration::from_secs(20);
        // More than a pipe holds, so it must be read while it runs.
        let text = output_within(sh("yes check | head -n 50000"), limit).expect("prints");
        assert_eq!(text.lines().count(), 50_000);
        assert_eq!(output_within(sh("echo no; exit 1"), limit), None);
        let started = std::time::Instant::now();
        assert_eq!(
            output_within(sh("exec sleep 30"), Duration::from_millis(200)),
            None
        );
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}
