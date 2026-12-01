//! The pod: runs the agent on its own PTY behind the real terminal, which it holds in raw mode.
//!
//! Threads copy stdin to the PTY and the PTY to stdout, wait for the agent and catch signals;
//! the calling thread owns the decisions and reads their events from one channel.

use std::env;
use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, ExitStatus};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use nix::sys::signal::{kill, Signal};
use nix::unistd::Pid;
use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGWINCH};
use signal_hook::iterator::Signals;

use crate::sys;

mod safety;
mod unsent;

/// After the agent exits, how long its last output may take to drain; a leftover grandchild
/// can hold the PTY open forever.
const DRAIN_WAIT: Duration = Duration::from_secs(2);
/// After a hangup is forwarded, how long the agent gets to exit.
const HANGUP_WAIT: Duration = Duration::from_secs(10);
/// Test hook: when set to 1, the pod panics right after the agent starts.
const TEST_PANIC_ENV: &str = "CRYOPOD_TEST_PANIC";

enum Event {
    Exited(ExitStatus),
    Signal(i32),
    InputClosed,
    OutputDone,
}

/// Runs `bin` (seen as `name`) with `args` on a PTY until it exits or the terminal hangs up.
/// Returns the agent's exit code, or 128 + signal number.
pub(crate) fn run(name: &str, bin: &Path, args: &[String]) -> i32 {
    sys::restore_on_panic();
    let ws = sys::winsize(io::stdin()).unwrap_or_default();
    let raw = match sys::RawMode::enable(io::stdin()) {
        Ok(raw) => raw,
        Err(e) => {
            eprintln!("cryopod: raw mode: {e}");
            return 1;
        }
    };
    let code = match start(name, bin, args, &ws) {
        Ok(agent) => {
            let test_panic = env::var(TEST_PANIC_ENV).is_ok_and(|v| v == "1");
            assert!(!test_panic, "{TEST_PANIC_ENV} is set");
            agent.proxy().unwrap_or_else(|e| {
                eprint!("cryopod: {e}\r\n");
                1
            })
        }
        Err(e) => {
            eprint!("cryopod: start {name}: {e}\r\n");
            1
        }
    };
    drop(raw);
    code
}

/// The agent's run on its PTY, with the signals the pod handles already caught.
struct Agent {
    master: OwnedFd,
    child: Child,
    signals: Signals,
}

fn start(name: &str, bin: &Path, args: &[String], ws: &sys::Winsize) -> io::Result<Agent> {
    let signals = Signals::new([SIGWINCH, SIGHUP, SIGTERM, SIGINT, SIGQUIT])?;
    let (master, slave) = sys::openpty(ws)?;
    let child = sys::spawn_on_pty(Command::new(bin).arg0(name).args(args), &slave)?;
    Ok(Agent {
        master,
        child,
        signals,
    })
}

impl Agent {
    /// Copies both ways until the agent exits or the terminal hangs up; returns the exit code.
    fn proxy(self) -> io::Result<i32> {
        let Agent {
            master,
            mut child,
            mut signals,
        } = self;
        let pid = Pid::from_raw(i32::try_from(child.id()).map_err(io::Error::other)?);
        let (tx, rx) = mpsc::channel();
        let to_agent = File::from(master.try_clone()?);
        let stdin = File::from(io::stdin().as_fd().try_clone_to_owned()?);
        spawn_sender(&tx, move |tx| copy_input(stdin, to_agent, &tx));
        let from_agent = File::from(master.try_clone()?);
        let stdout = File::from(io::stdout().as_fd().try_clone_to_owned()?);
        spawn_sender(&tx, move |tx| copy_output(from_agent, stdout, &tx));
        spawn_sender(&tx, move |tx| {
            if let Ok(status) = child.wait() {
                let _ = tx.send(Event::Exited(status));
            }
        });
        spawn_sender(&tx, move |tx| {
            for sig in signals.forever() {
                let _ = tx.send(Event::Signal(sig));
            }
        });
        drop(tx);
        Ok(event_loop(&rx, &master, pid))
    }
}

fn spawn_sender(tx: &Sender<Event>, f: impl FnOnce(Sender<Event>) + Send + 'static) {
    let tx = tx.clone();
    thread::spawn(move || f(tx));
}

fn event_loop(rx: &Receiver<Event>, master: &OwnedFd, pid: Pid) -> i32 {
    // The PTY read often ends before wait() returns; then there is nothing left to drain.
    let mut output_done = false;
    loop {
        let Ok(event) = rx.recv() else { return 1 };
        match event {
            Event::Exited(status) => {
                if !output_done {
                    drain(rx);
                }
                return exit_code(status);
            }
            Event::OutputDone => output_done = true,
            Event::Signal(SIGWINCH) => {
                if let Ok(ws) = sys::winsize(io::stdin()) {
                    let _ = sys::set_winsize(master, &ws);
                }
            }
            Event::Signal(sig @ (SIGHUP | SIGTERM)) => return hangup(rx, pid, sig),
            Event::InputClosed => return hangup(rx, pid, SIGHUP),
            // SIGINT, SIGQUIT: ignored, so the terminal is never left raw.
            Event::Signal(_) => {}
        }
    }
}

/// Waits until the agent's output has reached the terminal, at most [`DRAIN_WAIT`].
fn drain(rx: &Receiver<Event>) {
    let deadline = Instant::now() + DRAIN_WAIT;
    while let Ok(event) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        if matches!(event, Event::OutputDone) {
            return;
        }
    }
}

/// Forwards `sig` to the agent, waits at most [`HANGUP_WAIT`] for it, and returns 128 + `sig`.
fn hangup(rx: &Receiver<Event>, pid: Pid, sig: i32) -> i32 {
    if let Ok(s) = Signal::try_from(sig) {
        let _ = kill(pid, s);
    }
    let deadline = Instant::now() + HANGUP_WAIT;
    loop {
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Event::Exited(_))
            | Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => break,
            Ok(_) => {}
        }
    }
    128 + sig
}

fn exit_code(status: ExitStatus) -> i32 {
    status
        .code()
        .or_else(|| status.signal().map(|s| 128 + s))
        .unwrap_or(1)
}

fn copy_input(mut from: File, mut to: File, tx: &Sender<Event>) {
    let mut buf = [0u8; 4096];
    loop {
        match from.read(&mut buf) {
            Ok(0) => break,
            // A write error means the agent is gone; its exit event ends the pod.
            Ok(n) => drop(to.write_all(&buf[..n])),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    let _ = tx.send(Event::InputClosed);
}

fn copy_output(mut from: File, mut to: File, tx: &Sender<Event>) {
    let mut buf = vec![0u8; 32 << 10];
    loop {
        match from.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => drop(to.write_all(&buf[..n])),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    let _ = tx.send(Event::OutputDone);
}
