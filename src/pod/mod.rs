//! The pod: runs the agent on its own PTY behind the real terminal, which it holds in raw mode,
//! and freezes and thaws it.
//!
//! Threads read stdin, the PTY and signals, write keys, wait for the agent, tick and serve the
//! control socket; one thread ([`event_loop::Loop`]) owns all pod state and reads their events
//! from one channel.

mod event_loop;
mod proxy;
pub(crate) mod safety;
mod screen;
mod unsent;
mod win32_input;

use std::env;
use std::fs::File;
use std::io::{self, ErrorKind, Read};
#[cfg(unix)]
use std::os::fd::AsFd;
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
#[cfg(windows)]
use std::os::windows::io::AsHandle;
use std::process::ExitStatus;
use std::sync::atomic::AtomicI64;
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

#[cfg(unix)]
use nix::poll::PollFlags;
#[cfg(unix)]
use signal_hook::iterator::Signals;

use crate::agents::Agent;
use crate::config::Config;
use crate::state::{self, Pod};
#[cfg(unix)]
use crate::sys::{SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGWINCH};
use crate::{cli, sys};
use event_loop::{Event, Loop, Settings};
use proxy::Sinks;
use screen::Screen;

/// How long a freeze waits for the agent after its SIGTERM; `CRYOPOD_TERM_WAIT` overrides it.
const TERM_WAIT: Duration = Duration::from_secs(20);
/// How often the pod checks whether it may auto-freeze; `CRYOPOD_TICK` overrides it.
const TICK: Duration = Duration::from_secs(30);
/// A shell under the agent this old may run a background command; `CRYOPOD_BG_SECONDS`.
const BG_MIN: Duration = Duration::from_secs(15);
/// Test hook: when set to 1, the pod's loop panics on the first key.
const TEST_PANIC_ENV: &str = "CRYOPOD_TEST_PANIC";
/// Test hook: a duration every background check waits before it reads ps and the session.
const TEST_GATHER_DELAY_ENV: &str = "CRYOPOD_TEST_GATHER_DELAY";
/// Test hook: a further delay for the gathers of check and freeze requests only, so a tick's
/// gather can start later and finish first.
const TEST_CONTROL_GATHER_DELAY_ENV: &str = "CRYOPOD_TEST_CONTROL_GATHER_DELAY";

/// Runs `agent` (found on PATH as `name`) with `args` in a pod until it ends or the user quits.
/// Returns the agent's exit code, 128 + a signal number, or 0 after q on the frozen screen.
pub(crate) fn run(agent: Box<dyn Agent>, name: &str, args: &[String], cfg: Config) -> i32 {
    let id = i32::try_from(std::process::id()).unwrap_or(i32::MAX);
    sys::restore_on_panic();
    clean_up_on_panic(id);
    let Some(bin) = cli::look_path(name) else {
        eprintln!("cryopod: {name}: command not found");
        return 127;
    };
    let cwd = match env::current_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("cryopod: {e}");
            return 1;
        }
    };
    // Caught before raw mode starts: a SIGTERM in between must not leave the terminal raw.
    #[cfg(unix)]
    let signals = match Signals::new([SIGWINCH, SIGHUP, SIGTERM, SIGINT, SIGQUIT]) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("cryopod: signals: {e}");
            return 1;
        }
    };
    #[cfg(windows)]
    let signals = match sys::console_signals() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("cryopod: console events: {e}");
            return 1;
        }
    };
    // A terminal left non-blocking would fail reads and writes with EAGAIN.
    let _ = sys::clear_nonblocking(io::stdin());
    let _ = sys::clear_nonblocking(io::stdout());
    let raw = match sys::RawMode::enable(io::stdin()) {
        Ok(raw) => raw,
        Err(e) => {
            eprintln!("cryopod: raw mode: {e}");
            return 1;
        }
    };
    let set = Settings {
        name: name.to_owned(),
        bin: bin.clone(),
        cfg,
        bg_min: env_seconds("CRYOPOD_BG_SECONDS").unwrap_or(BG_MIN),
        term_wait: env_duration("CRYOPOD_TERM_WAIT").unwrap_or(TERM_WAIT),
        tick: env_duration("CRYOPOD_TICK").unwrap_or(TICK),
        test_panic: env::var(TEST_PANIC_ENV).is_ok_and(|v| v == "1"),
        test_gather_delay: env_duration(TEST_GATHER_DELAY_ENV).unwrap_or_default(),
        test_control_gather_delay: env_duration(TEST_CONTROL_GATHER_DELAY_ENV).unwrap_or_default(),
    };
    let p = Pod {
        id,
        agent: agent.name().to_owned(),
        bin: bin.to_string_lossy().into_owned(),
        name: name.to_owned(),
        cwd: cwd.to_string_lossy().into_owned(),
        home: agent
            .home()
            .map(|h| h.to_string_lossy().into_owned())
            .unwrap_or_default(),
        ..Pod::default()
    };
    let (tx, rx) = mpsc::channel();
    spawn_input(&tx);
    spawn_signals(signals, &tx);
    let sinks = Sinks {
        screen: Arc::new(Screen::new()),
        last_out: Arc::new(AtomicI64::new(0)),
        events: tx,
    };
    let code = Loop::new(Arc::from(agent), set, p, sinks).run(args, &rx);
    drop(rx); // a control request still waiting gets "the pod is closing"
    state::remove(id);
    drop(raw);
    code
}

/// Adds to the panic hook what the pod's epilogue does, since `panic = "abort"` skips it:
/// focus reporting off, and the pod file and socket removed (best effort; `list` also removes
/// the files of dead pods). The terminal comes first: focus off, then the restore in
/// [`sys::restore_on_panic`], and only then the file cleanup, which may be slow.
fn clean_up_on_panic(id: i32) {
    let then = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        screen::focus_off_after_panic();
        then(info);
        state::remove(id);
    }));
}

/// Reads stdin on its own thread; each chunk carries its arrival time.
fn spawn_input(tx: &Sender<Event>) {
    let tx = tx.clone();
    #[cfg(unix)]
    let stdin = io::stdin().as_fd().try_clone_to_owned().map(File::from);
    #[cfg(windows)]
    let stdin = io::stdin().as_handle().try_clone_to_owned().map(File::from);
    thread::spawn(move || {
        let Ok(mut stdin) = stdin else {
            let _ = tx.send(Event::InputClosed);
            return;
        };
        let mut buf = [0u8; 4096];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if tx
                        .send(Event::Input(buf[..n].to_vec(), Instant::now()))
                        .is_err()
                    {
                        return;
                    }
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                // made non-blocking after the start: wait for input, then read again
                #[cfg(unix)]
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    if sys::wait_ready(stdin.as_fd(), PollFlags::POLLIN).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = tx.send(Event::InputClosed);
    });
}

#[cfg(unix)]
fn spawn_signals(mut signals: Signals, tx: &Sender<Event>) {
    let tx = tx.clone();
    thread::spawn(move || {
        for sig in signals.forever() {
            if tx.send(Event::Signal(sig)).is_err() {
                return;
            }
        }
    });
}

#[cfg(windows)]
fn spawn_signals(signals: mpsc::Receiver<i32>, tx: &Sender<Event>) {
    let tx = tx.clone();
    thread::spawn(move || {
        for sig in signals {
            if tx.send(Event::Signal(sig)).is_err() {
                return;
            }
        }
    });
}

#[cfg(unix)]
fn exit_code(status: ExitStatus) -> i32 {
    status
        .code()
        .or_else(|| status.signal().map(|s| 128 + s))
        .unwrap_or(1)
}

#[cfg(windows)]
fn exit_code(status: ExitStatus) -> i32 {
    status.code().unwrap_or(1)
}

/// A positive Go duration (`500ms`, `1m30s`) from the environment.
fn env_duration(key: &str) -> Option<Duration> {
    go_duration(&env::var(key).ok()?).filter(|d| !d.is_zero())
}

/// Seconds (a float, 0 or more) from the environment.
fn env_seconds(key: &str) -> Option<Duration> {
    let f: f64 = env::var(key).ok()?.parse().ok()?;
    Duration::try_from_secs_f64(f).ok()
}

/// Go's `time.ParseDuration` for durations that are not negative.
fn go_duration(s: &str) -> Option<Duration> {
    let mut rest = s.strip_prefix('+').unwrap_or(s);
    if rest == "0" {
        return Some(Duration::ZERO);
    }
    if rest.is_empty() {
        return None;
    }
    let mut nanos = 0.0_f64;
    while !rest.is_empty() {
        let n = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        let num: f64 = rest[..n].parse().ok()?;
        rest = &rest[n..];
        let u = rest
            .find(|c: char| c.is_ascii_digit() || c == '.')
            .unwrap_or(rest.len());
        let unit = match &rest[..u] {
            "ns" => 1.0,
            "us" | "µs" | "μs" => 1e3,
            "ms" => 1e6,
            "s" => 1e9,
            "m" => 60e9,
            "h" => 3600e9,
            _ => return None,
        };
        nanos += num * unit;
        rest = &rest[u..];
    }
    Duration::try_from_secs_f64(nanos / 1e9).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn go_durations() {
        let ms = Duration::from_millis;
        for (s, want) in [
            ("1s", Some(ms(1000))),
            ("500ms", Some(ms(500))),
            ("1m30s", Some(ms(90_000))),
            ("1.5h", Some(ms(5_400_000))),
            ("+2s", Some(ms(2000))),
            ("0", Some(Duration::ZERO)),
            ("", None),
            ("5", None),
            ("-1s", None),
            ("1x", None),
            ("s", None),
        ] {
            assert_eq!(go_duration(s), want, "{s:?}");
        }
    }
}
