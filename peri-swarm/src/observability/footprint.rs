//! Process footprint: RSS, open file descriptors and thread count.
//!
//! The snapshot reports these as `null` where the platform offers no cheap,
//! dependency-free reading. Linux reads `/proc/self`; macOS uses `getrusage`
//! and the Mach task info; every other target reports `null` instead of
//! guessing. This is a diagnostic side-channel, not a memory metric.

use serde::Serialize;

/// One process-footprint reading. `rss_source` names the reading so two
/// platforms never silently compare different definitions.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct ProcessFootprint {
    pub rss_bytes: Option<u64>,
    pub rss_source: Option<&'static str>,
    pub fds: Option<u64>,
    pub threads: Option<u64>,
}

/// Read the current process footprint; unsupported fields stay `None`.
#[must_use]
pub fn read_footprint() -> ProcessFootprint {
    imp::read()
}

#[cfg(target_os = "linux")]
mod imp {
    use super::ProcessFootprint;

    pub(super) fn read() -> ProcessFootprint {
        ProcessFootprint {
            rss_bytes: statm_resident_bytes(),
            rss_source: Some("proc_statm"),
            // `read_dir` itself holds the descriptor being listed; the entry
            // count is one higher than the process's own descriptors.
            fds: super::count_entries("/proc/self/fd").map(|count| count.saturating_sub(1)),
            threads: super::count_entries("/proc/self/task"),
        }
    }

    fn statm_resident_bytes() -> Option<u64> {
        let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
        let resident_pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
        // SAFETY: `sysconf` only reads process-wide limits.
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let page_size = u64::try_from(page_size).ok().filter(|size| *size > 0)?;
        resident_pages.checked_mul(page_size)
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::ProcessFootprint;

    pub(super) fn read() -> ProcessFootprint {
        ProcessFootprint {
            rss_bytes: max_rss_bytes(),
            rss_source: Some("getrusage_maxrss"),
            // `/dev/fd` lists the descriptor used to read it, same as Linux.
            fds: super::count_entries("/dev/fd").map(|count| count.saturating_sub(1)),
            threads: task_thread_count(),
        }
    }

    /// `ru_maxrss` is the peak resident set in bytes on macOS (kilobytes on
    /// Linux, which is why the other platform reads `/proc/self/statm`).
    fn max_rss_bytes() -> Option<u64> {
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
        // SAFETY: getrusage writes the whole struct on success and only reads
        // process-wide accounting.
        if unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } != 0 {
            return None;
        }
        // SAFETY: the successful call initialized the struct.
        let usage = unsafe { usage.assume_init() };
        u64::try_from(usage.ru_maxrss).ok()
    }

    fn task_thread_count() -> Option<u64> {
        let mut info = std::mem::MaybeUninit::<libc::proc_taskinfo>::uninit();
        let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
        // SAFETY: proc_pidinfo fills at most `size` bytes into `info` and
        // reports how many it wrote.
        let written = unsafe {
            libc::proc_pidinfo(
                libc::getpid(),
                libc::PROC_PIDTASKINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        if written != size {
            return None;
        }
        // SAFETY: a full-size write initialized the struct.
        let info = unsafe { info.assume_init() };
        u64::try_from(info.pti_threadnum).ok()
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod imp {
    use super::ProcessFootprint;

    pub(super) fn read() -> ProcessFootprint {
        ProcessFootprint::default()
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn count_entries(path: &str) -> Option<u64> {
    let entries = std::fs::read_dir(path).ok()?;
    u64::try_from(entries.filter(|entry| entry.is_ok()).count()).ok()
}
