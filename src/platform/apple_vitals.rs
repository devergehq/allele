//! How busy this Mac is, and what it has left (DEV-1778). Reads a few counters
//! that macOS keeps; needs no permission.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::OnceLock;

use super::{CpuTicks, Memory};

pub(crate) struct AppleVitals;

/// Each call of `mach_host_self` takes another reference to the port, so one
/// is kept.
#[allow(deprecated)] // `libc` points at `mach2`, which we don't otherwise need.
fn host() -> libc::mach_port_t {
    static HOST: OnceLock<libc::mach_port_t> = OnceLock::new();
    // SAFETY: takes nothing and returns a port name.
    *HOST.get_or_init(|| unsafe { libc::mach_host_self() })
}

impl super::Vitals for AppleVitals {
    fn cpu_ticks(&self) -> Option<CpuTicks> {
        let mut info = libc::host_cpu_load_info { cpu_ticks: [0; 4] };
        let mut count = libc::HOST_CPU_LOAD_INFO_COUNT;
        // SAFETY: `info` is as large as `count` says, in 32-bit words.
        let rc = unsafe {
            libc::host_statistics(
                host(),
                libc::HOST_CPU_LOAD_INFO,
                (&mut info as *mut libc::host_cpu_load_info).cast(),
                &mut count,
            )
        };
        if rc != libc::KERN_SUCCESS {
            return None;
        }
        let [user, system, idle, nice] = info.cpu_ticks;
        Some(CpuTicks {
            busy: user.wrapping_add(system).wrapping_add(nice),
            idle,
        })
    }

    fn load(&self) -> Option<f64> {
        let mut averages = [0f64; 3];
        // SAFETY: room for the three averages that are asked for.
        let got = unsafe { libc::getloadavg(averages.as_mut_ptr(), 3) };
        (got == 3).then_some(averages[1])
    }

    fn memory(&self) -> Option<Memory> {
        let mut level: libc::c_int = 0;
        let mut len = std::mem::size_of::<libc::c_int>();
        // SAFETY: the name ends in NUL, and `len` is the size of `level`.
        let rc = unsafe {
            libc::sysctlbyname(
                c"kern.memorystatus_vm_pressure_level".as_ptr(),
                (&mut level as *mut libc::c_int).cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 {
            return None;
        }
        pressure(level)
    }

    fn free_disk(&self, path: &Path) -> Option<u64> {
        // The folder may not exist before the first session.
        let there = path.ancestors().find(|p| p.exists())?;
        let there = CString::new(there.as_os_str().as_bytes()).ok()?;
        // SAFETY: all zeros is a valid `statvfs`, and the path ends in NUL.
        let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::statvfs(there.as_ptr(), &mut stats) };
        (rc == 0).then(|| u64::from(stats.f_bavail) * stats.f_frsize)
    }
}

/// The values of `DISPATCH_MEMORYPRESSURE_*`.
fn pressure(level: libc::c_int) -> Option<Memory> {
    match level {
        1 => Some(Memory::Normal),
        2 => Some(Memory::Warning),
        4 => Some(Memory::Critical),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::Vitals;

    #[test]
    fn this_mac_answers_all_of_it() {
        let ticks = AppleVitals.cpu_ticks().expect("ticks");
        assert!(ticks.busy > 0 && ticks.idle > 0, "{ticks:?}");
        assert!(AppleVitals.load().expect("load") >= 0.0);
        assert!(AppleVitals.memory().is_some());
        let missing = std::env::temp_dir().join("not-there").join("nor-this");
        assert!(AppleVitals.free_disk(&missing).expect("disk") > 0);
    }

    #[test]
    fn each_level_of_memory_pressure_is_known() {
        assert_eq!(pressure(1), Some(Memory::Normal));
        assert_eq!(pressure(2), Some(Memory::Warning));
        assert_eq!(pressure(4), Some(Memory::Critical));
        assert_eq!(pressure(3), None);
    }

    /// `statvfs` has two block sizes, and the wrong one is off by 256 times.
    #[test]
    fn free_disk_is_what_df_says() {
        let folder = std::env::temp_dir();
        let df = std::process::Command::new("/bin/df")
            .arg("-k")
            .arg(&folder)
            .output()
            .expect("df");
        let table = String::from_utf8_lossy(&df.stdout).into_owned();
        let row = table.lines().nth(1).expect("a row");
        let free = row.split_whitespace().nth(3).expect("a column");
        let df = free.parse::<u64>().expect("a number") * 1024;
        let ours = AppleVitals.free_disk(&folder).expect("disk");
        // Others write to the disk meanwhile.
        assert!(ours > df / 2 && ours < df * 2, "{ours} here, {df} in df");
    }
}
