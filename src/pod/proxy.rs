//! One run of the agent on its own PTY: threads read its output, write its keys and wait for it.

use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
#[cfg(unix)]
use std::os::fd::AsFd;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::ExitStatus;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
#[cfg(unix)]
use nix::sys::signal::{kill, Signal};
#[cfg(unix)]
use nix::unistd::Pid;

use super::event_loop::Event;
use super::screen::Screen;
use crate::sys;

/// After the agent exits, how long its last output may take to drain; a leftover grandchild
/// can hold the PTY open forever.
const DRAIN_WAIT: Duration = Duration::from_secs(2);
/// Windows only: how long a killed agent's job gets to show its exit.
#[cfg(windows)]
const KILL_WAIT: Duration = Duration::from_secs(5);

#[derive(Debug, Default)]
struct Status {
    exit: Option<ExitStatus>,
    /// The PTY read ended.
    out_done: bool,
}

/// What the agent's threads report, with a condvar to wait on it.
#[derive(Debug, Default)]
struct Shared {
    status: Mutex<Status>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Status> {
        self.status.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn update(&self, f: impl FnOnce(&mut Status)) {
        f(&mut self.lock());
        self.changed.notify_all();
    }

    /// Waits up to `timeout` for `done`; returns whether it holds.
    fn wait(&self, timeout: Duration, done: impl Fn(&Status) -> bool) -> bool {
        let g = self.lock();
        let (g, _) = self
            .changed
            .wait_timeout_while(g, timeout, |s| !done(s))
            .unwrap_or_else(PoisonError::into_inner);
        done(&g)
    }
}

/// Unix nanoseconds of `t`; 0 means never.
pub(super) fn nanos(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX))
}

/// The agent on its PTY.
#[derive(Debug)]
pub(super) struct Proc {
    pub(super) pid: i32,
    pub(super) generation: u64,
    /// The agent's terminal: resizes and signals go through it.
    pty: sys::Pty,
    /// Keys for the agent; a thread writes them so a stalled agent cannot block the loop.
    keys: Option<Sender<Vec<u8>>>,
    shared: Arc<Shared>,
    /// Closing (dropping) this wakes the output reader so it lets go of the PTY.
    #[cfg(unix)]
    stop_reader: Option<UnixStream>,
}

/// Where an agent run reports: its output, the time of its last output, and its exit.
#[derive(Debug)]
pub(super) struct Sinks {
    pub(super) screen: Arc<Screen>,
    /// Unix nanoseconds of the last agent output; 0: none yet.
    pub(super) last_out: Arc<AtomicI64>,
    pub(super) events: Sender<Event>,
}

/// Runs `bin` (seen as `name`) with `args` and the extra `env` in `dir` on a new PTY sized like
/// stdin. Its output goes to the screen under `generation`; its exit is posted as an event.
pub(super) fn start(
    bin: &Path,
    name: &str,
    args: &[String],
    env: &[(&str, &str)],
    dir: &Path,
    generation: u64,
    sinks: &Sinks,
) -> io::Result<Proc> {
    let Sinks {
        screen,
        last_out,
        events,
    } = sinks;
    let ws = sys::winsize(io::stdin()).unwrap_or_default();
    let (pty, mut child) = sys::spawn_agent(bin, name, args, env, dir, &ws)?;
    let pid = i32::try_from(child.id()).map_err(io::Error::other)?;
    let shared = Arc::new(Shared::default());
    #[cfg(unix)]
    let (stop_reader, stop_seen) = UnixStream::pair()?;
    screen.set_generation(Some(generation));

    let (from_agent, out, sh) = (pty.output()?, Arc::clone(screen), Arc::clone(&shared));
    let last = Arc::clone(last_out);
    let sink = move |b: &[u8]| {
        out.agent(generation, b);
        last.store(nanos(SystemTime::now()), Ordering::Relaxed);
    };
    #[cfg(unix)]
    thread::spawn(move || {
        read_output(from_agent, &stop_seen, sink);
        sh.update(|s| s.out_done = true);
    });
    #[cfg(windows)]
    thread::spawn(move || {
        read_output(from_agent, sink);
        sh.update(|s| s.out_done = true);
    });

    let (keys, keys_rx) = mpsc::channel::<Vec<u8>>();
    let mut to_agent = pty.input()?;
    thread::spawn(move || {
        for b in keys_rx {
            // A write error means the agent is gone; its exit event ends the run.
            let _ = to_agent.write_all(&b);
        }
    });

    let (sh, ev) = (Arc::clone(&shared), events.clone());
    thread::spawn(move || {
        if let Ok(status) = child.wait() {
            sh.update(|s| s.exit = Some(status));
            let _ = ev.send(Event::Exited(generation));
        }
    });

    Ok(Proc {
        pid,
        generation,
        pty,
        keys: Some(keys),
        shared,
        #[cfg(unix)]
        stop_reader: Some(stop_reader),
    })
}

/// Copies PTY output to `sink` until the PTY closes or `stop` becomes readable (closed).
#[cfg(unix)]
fn read_output(mut from: File, stop: &UnixStream, mut sink: impl FnMut(&[u8])) {
    let mut buf = vec![0u8; 32 << 10];
    loop {
        let mut fds = [
            PollFd::new(from.as_fd(), PollFlags::POLLIN),
            PollFd::new(stop.as_fd(), PollFlags::POLLIN),
        ];
        match poll(&mut fds, PollTimeout::NONE) {
            Ok(_) => {}
            Err(nix::errno::Errno::EINTR) => continue,
            Err(_) => return,
        }
        if fds[1].any().unwrap_or(true) {
            return;
        }
        match from.read(&mut buf) {
            Ok(0) => return,
            Ok(n) => sink(&buf[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// Copies PTY output to `sink` until the pseudoconsole closes. The read cannot be interrupted,
/// so a stop is the pseudoconsole's close: the pipe then ends, and the generation check drops
/// any output that still arrives.
#[cfg(windows)]
fn read_output(mut from: File, mut sink: impl FnMut(&[u8])) {
    let mut buf = vec![0u8; 32 << 10];
    loop {
        match from.read(&mut buf) {
            Ok(0) => return,
            Ok(n) => sink(&buf[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

impl Proc {
    pub(super) fn send(&self, b: Vec<u8>) {
        if let Some(k) = &self.keys {
            let _ = k.send(b);
        }
    }

    /// Sends `sig` unless the agent was already reaped (its pid may belong to someone else).
    #[cfg(unix)]
    pub(super) fn signal(&self, sig: i32) {
        let s = self.shared.lock();
        if s.exit.is_none() {
            if let Ok(sig) = Signal::try_from(sig) {
                let _ = kill(Pid::from_raw(self.pid), sig);
            }
        }
    }

    /// Windows has no signals to send: closing the pseudoconsole asks the agent to exit.
    #[cfg(windows)]
    pub(super) fn signal(&self, sig: i32) {
        if sig == sys::SIGTERM || sig == sys::SIGHUP {
            self.pty.hang_up();
        }
    }

    /// Waits up to `timeout` for the agent to exit; returns whether it did.
    #[cfg(unix)]
    pub(super) fn wait_exit(&self, timeout: Duration) -> bool {
        self.shared.wait(timeout, |s| s.exit.is_some())
    }

    /// Waits up to `timeout` for the agent to exit, then ends its job: a stop on Windows is
    /// the close and this wait, since there is no SIGKILL to send. Returns whether it exited.
    #[cfg(windows)]
    pub(super) fn wait_exit(&self, timeout: Duration) -> bool {
        if self.shared.wait(timeout, |s| s.exit.is_some()) {
            return true;
        }
        self.pty.kill_tree();
        self.shared.wait(KILL_WAIT, |s| s.exit.is_some())
    }

    pub(super) fn exit_status(&self) -> Option<ExitStatus> {
        self.shared.lock().exit
    }

    pub(super) fn resize(&self) {
        if let Ok(ws) = sys::winsize(io::stdin()) {
            let _ = self.pty.resize(&ws);
        }
    }

    /// Runs after the agent exited: lets its last output drain, then cuts it off.
    pub(super) fn end(&mut self, screen: &Screen) {
        self.shared.wait(DRAIN_WAIT, |s| s.out_done);
        screen.set_generation(None);
        self.keys = None;
        #[cfg(unix)]
        {
            self.stop_reader = None;
        }
    }
}
