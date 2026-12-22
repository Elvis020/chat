//! Process resource limits adjusted at launch.

#[cfg(target_os = "macos")]
const OPEN_MAX: libc::rlim_t = 10240;

/// Lifts the open-files limit from the 256 an app from the Dock starts with,
/// which a burst of git, language servers, terminals and agents runs past
/// ("Too many open files"). macOS refuses more than `OPEN_MAX` (10240) for one
/// process, whatever the hard limit says.
#[cfg(target_os = "macos")]
pub fn raise_open_files() {
    // SAFETY: `rlimit` is a plain C struct; `getrlimit` and `setrlimit` only
    // access the provided pointer for the duration of the call.
    unsafe {
        let mut limit: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 {
            return;
        }
        let want = limit.rlim_max.min(OPEN_MAX);
        if limit.rlim_cur < want {
            limit.rlim_cur = want;
            libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub fn raise_open_files() {}

#[cfg(test)]
mod tests {
    use super::raise_open_files;

    #[test]
    fn raise_open_files_runs_cleanly_and_is_idempotent() {
        raise_open_files();
        #[cfg(target_os = "macos")]
        {
            let get = || unsafe {
                let mut limit: libc::rlimit = std::mem::zeroed();
                let rc = libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit);
                assert_eq!(rc, 0, "getrlimit(RLIMIT_NOFILE) should succeed");
                limit
            };
            let after_first = get();
            let want = after_first.rlim_max.min(super::OPEN_MAX);
            assert!(
                after_first.rlim_cur >= want,
                "expected soft limit {} >= {}",
                after_first.rlim_cur,
                want
            );
            raise_open_files();
            let after_second = get();
            assert_eq!(after_first.rlim_cur, after_second.rlim_cur);
        }
    }
}
