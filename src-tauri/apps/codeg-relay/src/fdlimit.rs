//! Open file limit: every connection is a file descriptor, and the usual
//! soft limit (1024) is far below what a relay serves. At start the soft
//! limit is raised to the hard one; failing that only logs, and the limit
//! the process got stays.

/// Raises `RLIMIT_NOFILE`'s soft limit to its hard limit (Unix).
#[cfg(unix)]
pub(crate) fn raise_nofile_limit() {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `getrlimit` only writes the struct it is given.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
        tracing::warn!(
            target: "codeg_relay::server",
            error = %std::io::Error::last_os_error(),
            "cannot read the open file limit"
        );
        return;
    }
    let target = target_soft_limit(limit.rlim_max);
    if limit.rlim_cur >= target {
        tracing::info!(
            target: "codeg_relay::server",
            limit = limit.rlim_cur,
            "open file limit"
        );
        return;
    }
    let raised = libc::rlimit {
        rlim_cur: target,
        rlim_max: limit.rlim_max,
    };
    // SAFETY: `setrlimit` only reads the struct it is given.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raised) } != 0 {
        tracing::warn!(
            target: "codeg_relay::server",
            limit = limit.rlim_cur,
            wanted = target,
            error = %std::io::Error::last_os_error(),
            "cannot raise the open file limit; connections past it are refused"
        );
        return;
    }
    tracing::info!(
        target: "codeg_relay::server",
        from = limit.rlim_cur,
        to = target,
        "raised the open file limit"
    );
}

/// macOS refuses a soft limit above `OPEN_MAX` even with an unlimited hard
/// limit; elsewhere the hard limit is the target.
#[cfg(unix)]
fn target_soft_limit(hard: libc::rlim_t) -> libc::rlim_t {
    #[cfg(target_os = "macos")]
    {
        const OPEN_MAX: libc::rlim_t = 10_240;
        hard.min(OPEN_MAX)
    }
    #[cfg(not(target_os = "macos"))]
    {
        hard
    }
}

#[cfg(not(unix))]
pub(crate) fn raise_nofile_limit() {}
