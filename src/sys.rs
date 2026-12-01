//! Platform calls: PTY, termios, window size, exec. Every `unsafe` block in the crate lives here.

use std::io::{self, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::fcntl::{fcntl, FcntlArg, FdFlag, OFlag};
use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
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

/// Clears `O_NONBLOCK` on `fd`'s open file. A terminal shared with other programs can be left
/// non-blocking (Node CLIs do this); the pod's reads and writes expect it to block.
pub(crate) fn clear_nonblocking(fd: impl AsFd) -> io::Result<()> {
    let fl = OFlag::from_bits_retain(fcntl(&fd, FcntlArg::F_GETFL)?);
    if fl.contains(OFlag::O_NONBLOCK) {
        fcntl(&fd, FcntlArg::F_SETFL(fl - OFlag::O_NONBLOCK))?;
    }
    Ok(())
}

/// Waits until `fd` is ready for `events`, or hung up or failed (the next read or write then
/// reports it): for a read or write that said it would block.
pub(crate) fn wait_ready(fd: BorrowedFd<'_>, events: PollFlags) -> io::Result<()> {
    loop {
        match poll(&mut [PollFd::new(fd, events)], PollTimeout::NONE) {
            Ok(_) => return Ok(()),
            Err(Errno::EINTR) => {}
            Err(e) => return Err(e.into()),
        }
    }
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

/// Makes `cmd` start in a new session with no controlling terminal. It is also its own process
/// group (pgid = pid), so `killpg` reaches its children; opening `/dev/tty` fails at once
/// instead of stopping it, as a background group on the user's terminal would be.
pub(crate) fn new_session(cmd: &mut Command) -> &mut Command {
    // SAFETY: the hook runs in the forked child before exec; setsid is async-signal-safe,
    // and the hook allocates nothing and takes no locks.
    unsafe { cmd.pre_exec(|| nix::unistd::setsid().map(drop).map_err(io::Error::from)) }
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

/// How long the panic hook waits for [`SAVED`]'s lock: another thread holds it only for a
/// `tcsetattr`, which takes microseconds.
const PANIC_LOCK_WAIT: Duration = Duration::from_millis(500);

/// Installs a panic hook that restores the terminal saved by [`RawMode::enable`] before the
/// default hook prints the message and the process aborts.
pub(crate) fn restore_on_panic() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // try_lock in a bounded retry: another thread may hold the lock for a moment, and a
        // panic while this thread holds it must not deadlock the hook.
        let deadline = Instant::now() + PANIC_LOCK_WAIT;
        loop {
            match SAVED.try_lock() {
                Ok(mut saved) => break restore(saved.take()),
                Err(TryLockError::Poisoned(p)) => break restore(p.into_inner().take()),
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(TryLockError::WouldBlock) => {
                    let _ = writeln!(
                        io::stderr(),
                        "cryopod: could not restore the terminal; run `stty sane`"
                    );
                    break;
                }
            }
        }
        default(info);
    }));
}

#[cfg(target_os = "macos")]
extern "C" {
    /// libmalloc: returns free pages of `zone` (null: every zone) to the system, down to
    /// `goal` bytes in use (0: as many as it can). Returns the bytes released.
    fn malloc_zone_pressure_relief(zone: *mut libc::c_void, goal: libc::size_t) -> libc::size_t;
}

/// Hands memory the allocator keeps after `free` back to the system. A pod's tick builds and
/// drops a process table; without this the freed pages stay dirty in the pod's footprint.
pub(crate) fn release_free_memory() {
    #[cfg(target_os = "macos")]
    // SAFETY: a null zone means all zones, which libmalloc documents; the call takes no locks
    // of ours and touches no memory we own.
    unsafe {
        malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: glibc's malloc_trim takes a padding size and only works on its own heap.
    unsafe {
        libc::malloc_trim(0);
    }
}

/// The local time zone's offset from UTC, in seconds, at `unix` seconds since the epoch.
pub(crate) fn utc_offset(unix: i64) -> io::Result<i32> {
    let mut tm = MaybeUninit::<libc::tm>::zeroed();
    // time_t is i64 on every release target; a 32-bit target fails to compile, not misbehaves.
    // SAFETY: localtime_r is the thread-safe form: it reads `unix` and writes one `tm` through
    // the second pointer, both live locals; it keeps no pointer to either after it returns.
    let r = unsafe { libc::localtime_r(&raw const unix, tm.as_mut_ptr()) };
    if r.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the memory was zeroed (a valid `tm`: integers and a null zone pointer), and
    // localtime_r succeeded, so it filled every field.
    let tm = unsafe { tm.assume_init() };
    i32::try_from(tm.tm_gmtoff).map_err(io::Error::other)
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

/// The raw `kern.procargs2` bytes of `pid` (macOS): an int32 argc, the exec path, padding, the
/// argv strings, then the environment.
#[cfg(target_os = "macos")]
pub(crate) fn procargs2(pid: i32) -> io::Result<Vec<u8>> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut len: libc::size_t = 0;
    // SAFETY: `mib` is a live array of the 3 ints `namelen` says; a null `oldp` only asks for
    // the size, which the kernel writes through `&mut len`, a live `size_t`.
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            std::ptr::null_mut(),
            &raw mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc == -1 {
        return Err(io::Error::last_os_error());
    }
    let mut buf = vec![0_u8; len];
    // SAFETY: `buf` has `len` writable bytes, and `len` tells the kernel that capacity; it
    // writes at most that many bytes and sets `len` to the number written.
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buf.as_mut_ptr().cast(),
            &raw mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc == -1 {
        return Err(io::Error::last_os_error());
    }
    buf.truncate(len);
    Ok(buf)
}
