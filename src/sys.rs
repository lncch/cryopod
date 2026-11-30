//! Platform calls: PTY, termios, window size, exec. Every `unsafe` block in the crate lives here.

use std::io;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, PoisonError, TryLockError};

use nix::fcntl::{fcntl, FcntlArg, FdFlag};
use nix::sys::termios::{self, ControlFlags, InputFlags, LocalFlags, OutputFlags, SetArg, Termios};

/// A terminal's size in cells and pixels.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Winsize {
    pub(crate) rows: u16,
    pub(crate) cols: u16,
    pub(crate) xpixel: u16,
    pub(crate) ypixel: u16,
}

impl From<&Winsize> for libc::winsize {
    fn from(w: &Winsize) -> Self {
        libc::winsize {
            ws_row: w.rows,
            ws_col: w.cols,
            ws_xpixel: w.xpixel,
            ws_ypixel: w.ypixel,
        }
    }
}

impl From<libc::winsize> for Winsize {
    fn from(w: libc::winsize) -> Self {
        Winsize {
            rows: w.ws_row,
            cols: w.ws_col,
            xpixel: w.ws_xpixel,
            ypixel: w.ws_ypixel,
        }
    }
}

/// Opens a PTY pair sized `ws`, returning `(master, slave)`; both are close-on-exec.
pub(crate) fn openpty(ws: &Winsize) -> io::Result<(OwnedFd, OwnedFd)> {
    let ws = libc::winsize::from(ws);
    let pty = nix::pty::openpty(&ws, None)?;
    for fd in [&pty.master, &pty.slave] {
        // openpty leaves both ends inheritable; the agent must hold only its own stdio copies.
        fcntl(fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))?;
    }
    Ok((pty.master, pty.slave))
}

/// Spawns `cmd` with `slave` as stdin, stdout, stderr and controlling terminal, in a new session.
pub(crate) fn spawn_on_pty(cmd: &mut Command, slave: &OwnedFd) -> io::Result<Child> {
    cmd.stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave.try_clone()?));
    // SAFETY: the hook runs in the forked child before exec; it calls only setsid and
    // ioctl, which are async-signal-safe, and allocates nothing and takes no locks.
    unsafe { cmd.pre_exec(become_session_leader) };
    cmd.spawn()
}

/// Starts a new session with fd 0 (the PTY slave, installed by std before this runs) as its
/// controlling terminal.
fn become_session_leader() -> io::Result<()> {
    nix::unistd::setsid()?;
    // SAFETY: TIOCSCTTY takes an int argument and touches no memory of ours.
    if unsafe { libc::ioctl(0, tiocsctty(), 0) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn tiocsctty() -> libc::c_ulong {
    libc::c_ulong::from(libc::TIOCSCTTY)
}

#[cfg(not(target_os = "macos"))]
fn tiocsctty() -> libc::Ioctl {
    libc::TIOCSCTTY
}

/// Reads the window size of the terminal on `fd`.
pub(crate) fn winsize(fd: impl AsFd) -> io::Result<Winsize> {
    let mut ws = libc::winsize {
        ws_row: 0,
        ws_col: 0,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: TIOCGWINSZ writes one `winsize` through the pointer, which points at a live,
    // properly aligned local; the fd is borrowed, so it stays open for the call.
    let rc = unsafe { libc::ioctl(fd.as_fd().as_raw_fd(), libc::TIOCGWINSZ, &raw mut ws) };
    if rc == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(ws.into())
}

/// Sets the window size of the terminal on `fd`; on a PTY master the kernel sends SIGWINCH
/// to the slave's foreground process group.
pub(crate) fn set_winsize(fd: impl AsFd, ws: &Winsize) -> io::Result<()> {
    let ws = libc::winsize::from(ws);
    // SAFETY: TIOCSWINSZ only reads one `winsize` through the pointer, which points at a live
    // local; the fd is borrowed, so it stays open for the call.
    let rc = unsafe { libc::ioctl(fd.as_fd().as_raw_fd(), libc::TIOCSWINSZ, &raw const ws) };
    if rc == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The terminal and settings to put back: by [`RawMode`]'s drop, or by the panic hook,
/// because `panic = "abort"` skips destructors.
static SAVED: Mutex<Option<(OwnedFd, Termios)>> = Mutex::new(None);

/// A terminal in raw mode; dropping it restores the settings it found.
#[derive(Debug)]
pub(crate) struct RawMode {
    _private: (),
}

impl RawMode {
    /// Puts the terminal on `fd` into raw mode, with the same flags as Go's `term.MakeRaw`.
    pub(crate) fn enable(fd: impl AsFd) -> io::Result<RawMode> {
        let saved = termios::tcgetattr(&fd)?;
        let mut raw = saved.clone();
        raw.input_flags &= !(InputFlags::IGNBRK
            | InputFlags::BRKINT
            | InputFlags::PARMRK
            | InputFlags::ISTRIP
            | InputFlags::INLCR
            | InputFlags::IGNCR
            | InputFlags::ICRNL
            | InputFlags::IXON);
        raw.output_flags &= !OutputFlags::OPOST;
        raw.local_flags &= !(LocalFlags::ECHO
            | LocalFlags::ECHONL
            | LocalFlags::ICANON
            | LocalFlags::ISIG
            | LocalFlags::IEXTEN);
        raw.control_flags &= !(ControlFlags::CSIZE | ControlFlags::PARENB);
        raw.control_flags |= ControlFlags::CS8;
        raw.control_chars[libc::VMIN] = 1;
        raw.control_chars[libc::VTIME] = 0;
        let owned = fd.as_fd().try_clone_to_owned()?;
        *SAVED.lock().unwrap_or_else(PoisonError::into_inner) = Some((owned, saved));
        if let Err(e) = termios::tcsetattr(&fd, SetArg::TCSANOW, &raw) {
            SAVED.lock().unwrap_or_else(PoisonError::into_inner).take();
            return Err(e.into());
        }
        Ok(RawMode { _private: () })
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        // The terminal must come back even if some thread panicked while holding the lock.
        restore(SAVED.lock().unwrap_or_else(PoisonError::into_inner).take());
    }
}

fn restore(saved: Option<(OwnedFd, Termios)>) {
    if let Some((fd, t)) = saved {
        let _ = termios::tcsetattr(&fd, SetArg::TCSANOW, &t);
    }
}

/// Installs a panic hook that restores the terminal saved by [`RawMode::enable`] before the
/// default hook prints the message and the process aborts.
pub(crate) fn restore_on_panic() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // try_lock: a panic while this thread holds the lock must not deadlock the hook.
        match SAVED.try_lock() {
            Ok(mut saved) => restore(saved.take()),
            Err(TryLockError::Poisoned(p)) => restore(p.into_inner().take()),
            Err(TryLockError::WouldBlock) => {}
        }
        default(info);
    }));
}

/// Replaces this process with `path`, which sees `argv0` as its name, `args` as its arguments
/// and the inherited environment plus `env`. Returns only on failure.
pub(crate) fn exec_as(
    argv0: &str,
    path: &Path,
    args: &[String],
    env: &[(String, String)],
) -> io::Error {
    Command::new(path)
        .arg0(argv0)
        .args(args)
        .envs(env.iter().map(|(k, v)| (k, v)))
        .exec()
}
