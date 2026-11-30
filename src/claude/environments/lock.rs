//! Whether another process holds the store. Chromium takes an `fcntl` write lock on the
//! `LOCK` file for as long as the app runs; this only asks the kernel, it never locks.

use std::path::Path;

/// Whether this platform lets chatkeep ask who holds the lock. Where it cannot ask, it does
/// not write.
pub(super) const CAN_PROBE: bool = cfg!(unix);

// Where the kernel cannot be asked, no answer is ever built.
#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Holder {
    Free,
    /// Held, by this process id when the kernel names one.
    Held(Option<u32>),
}

/// Ask the kernel whether a write lock on `path` would be granted.
#[cfg(unix)]
pub(super) fn probe(path: &Path) -> std::io::Result<Holder> {
    use std::os::fd::AsRawFd;

    // Read-only on purpose: the query needs no write access, and the store must not be
    // touched while its owner may still be there.
    let file = std::fs::File::open(path)?;
    // SAFETY: `flock` is plain data for which all zeroes is a valid value.
    let mut query: libc::flock = unsafe { std::mem::zeroed() };
    // The lock constants are `c_int` on some platforms and `c_short` on others.
    #[allow(clippy::unnecessary_cast)]
    {
        query.l_type = libc::F_WRLCK as libc::c_short;
        query.l_whence = libc::SEEK_SET as libc::c_short;
    }
    // SAFETY: the descriptor is open for the whole call and `query` is a valid `flock`.
    let outcome = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETLK, &mut query) };
    if outcome == -1 {
        return Err(std::io::Error::last_os_error());
    }
    #[allow(clippy::unnecessary_cast)]
    let free = query.l_type == libc::F_UNLCK as libc::c_short;
    if free {
        return Ok(Holder::Free);
    }
    Ok(Holder::Held(u32::try_from(query.l_pid).ok()))
}

#[cfg(not(unix))]
pub(super) fn probe(_path: &Path) -> std::io::Result<Holder> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "this platform has no lock query",
    ))
}
