//! Black-box tests of `version` and `run` (pass-through and the pod) against the e2e fake agent.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::symlink;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use nix::fcntl::{fcntl, FcntlArg, FdFlag};
use nix::pty::{openpty, Winsize};
use nix::sys::signal::{kill, Signal};
use nix::sys::termios::{tcgetattr, LocalFlags, Termios};
use nix::unistd::Pid;

const BIN: &str = env!("CARGO_BIN_EXE_cryopod");
const WAIT: Duration = Duration::from_secs(10);

/// Builds the Go fake agent once, as `<tmp>/fakebin/claude`, plus a `notanagent` link to it.
fn fakebin() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("fakebin");
        fs::create_dir_all(&dir).expect("create fakebin dir");
        let out = Command::new("go")
            .args(["build", "-o"])
            .arg(dir.join("claude"))
            .arg("./testdata/fakeagent")
            .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/e2e"))
            .output()
            .expect("these tests need Go on PATH to build tests/e2e/testdata/fakeagent");
        assert!(
            out.status.success(),
            "go build: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let link = dir.join("notanagent");
        let _ = fs::remove_file(&link);
        symlink(dir.join("claude"), &link).expect("link notanagent");
        dir
    })
}

/// A private scratch dir per test, so no test touches the owner's real home or state.
struct Scratch {
    dir: PathBuf,
}

impl Scratch {
    fn new() -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "t{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("home")).expect("create scratch home");
        Scratch { dir }
    }

    fn log(&self) -> PathBuf {
        self.dir.join("fake.log")
    }

    /// `cryopod <args>` with a clean environment: the fake agent first on PATH.
    fn cmd(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.args(args)
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", fakebin().display()))
            .env("HOME", self.dir.join("home"))
            .env("TERM", "xterm-256color")
            .env("CLAUDE_CONFIG_DIR", self.dir.join("claude"))
            .env("CRYOPOD_STATE", self.dir.join("state"))
            .env("FAKE_LOG", self.log());
        cmd
    }

    /// Waits for the fake agent's first log line (its argv, pid, ppid and env names).
    fn first_log_line(&self) -> String {
        let deadline = Instant::now() + WAIT;
        while Instant::now() < deadline {
            if let Some(line) = fs::read_to_string(self.log())
                .ok()
                .and_then(|s| s.lines().next().map(str::to_owned))
            {
                return line;
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!("the fake agent never logged");
    }

    fn wait_log(&self, needle: &str) {
        let deadline = Instant::now() + WAIT;
        while Instant::now() < deadline {
            if fs::read_to_string(self.log()).is_ok_and(|s| s.contains(needle)) {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!(
            "fake log never had {needle:?}: {:?}",
            fs::read_to_string(self.log())
        );
    }
}

/// A terminal for the binary under test: the test keeps the master and a slave copy.
struct Pty {
    master: File,
    slave: OwnedFd,
    out: Arc<Mutex<Vec<u8>>>,
}

impl Pty {
    fn new() -> Self {
        let ws = Winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let pty = openpty(&ws, None).expect("openpty");
        for fd in [&pty.master, &pty.slave] {
            fcntl(fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC)).expect("set FD_CLOEXEC");
        }
        let out = Arc::new(Mutex::new(Vec::new()));
        let mut reader = File::from(pty.master.try_clone().expect("clone pty master"));
        let sink = Arc::clone(&out);
        thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                sink.lock()
                    .expect("output lock poisoned")
                    .extend_from_slice(&buf[..n]);
            }
        });
        Pty {
            master: File::from(pty.master),
            slave: pty.slave,
            out,
        }
    }

    fn spawn(&self, mut cmd: Command) -> Child {
        cmd.stdin(Stdio::from(
            self.slave.try_clone().expect("clone pty slave"),
        ))
        .stdout(Stdio::from(
            self.slave.try_clone().expect("clone pty slave"),
        ))
        .stderr(Stdio::from(
            self.slave.try_clone().expect("clone pty slave"),
        ))
        .spawn()
        .expect("spawn cryopod")
    }

    fn output(&self) -> String {
        String::from_utf8_lossy(&self.out.lock().expect("output lock poisoned")).into_owned()
    }

    fn wait_for(&self, needle: &str) {
        let deadline = Instant::now() + WAIT;
        while Instant::now() < deadline {
            if self.output().contains(needle) {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!("terminal never showed {needle:?}; got {:?}", self.output());
    }

    fn termios(&self) -> Termios {
        tcgetattr(&self.slave).expect("tcgetattr")
    }

    fn resize(&self, rows: u16, cols: u16) {
        let ws = Winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: TIOCSWINSZ only reads one winsize through the pointer, which points at a
        // live local; the master fd is open for the whole call.
        let rc = unsafe {
            nix::libc::ioctl(
                self.master.as_raw_fd(),
                nix::libc::TIOCSWINSZ,
                &raw const ws,
            )
        };
        assert_eq!(rc, 0, "TIOCSWINSZ");
    }
}

fn wait_exit(child: &mut Child) -> ExitStatus {
    let deadline = Instant::now() + WAIT;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().expect("try_wait") {
            return status;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    panic!("cryopod did not exit");
}

fn pid_of(child: &Child) -> i32 {
    i32::try_from(child.id()).expect("pid fits in i32")
}

/// The `"pid":N` value of a fake-agent log line.
fn logged(line: &str, key: &str) -> i32 {
    let start = line
        .find(&format!("\"{key}\":"))
        .unwrap_or_else(|| panic!("no {key} in {line}"))
        + key.len()
        + 3;
    line[start..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .unwrap_or_else(|e| panic!("{key} in {line}: {e}"))
}

/// Settings equal to `want`, ignoring PENDIN: BSD kernels set it whenever ICANON turns back on.
fn assert_restored(got: &Termios, want: &Termios) {
    let flags = |t: &Termios| {
        (
            t.input_flags,
            t.output_flags,
            t.control_flags,
            t.local_flags - LocalFlags::PENDIN,
            t.control_chars,
        )
    };
    assert_eq!(flags(got), flags(want), "terminal settings restored");
}

fn is_cooked(t: &Termios) -> bool {
    t.local_flags
        .contains(LocalFlags::ICANON | LocalFlags::ECHO)
}

fn run_plain(args: &[&str]) -> Output {
    Scratch::new()
        .cmd(args)
        .stdin(Stdio::null())
        .output()
        .expect("run cryopod")
}

#[test]
fn version_prints_cargo_version() {
    for arg in ["version", "--version", "-V"] {
        let out = run_plain(&[arg]);
        assert!(out.status.success(), "{arg}");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            format!("cryopod {}\n", env!("CARGO_PKG_VERSION")),
            "{arg}"
        );
    }
}

#[test]
fn usage_errors() {
    let out = run_plain(&[]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).starts_with("usage:\n  cryopod run <agent> [args]")
    );
    let out = run_plain(&["run"]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "usage: cryopod run <agent> [args ...]\n"
    );
    let out = run_plain(&["run", "no-such-agent-xyz"]);
    assert_eq!(out.status.code(), Some(127));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "cryopod: no-such-agent-xyz: command not found\n"
    );
}

#[test]
fn pass_through_when_not_a_terminal() {
    let s = Scratch::new();
    let mut child = s
        .cmd(&["run", "claude", "--model", "x"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let status = wait_exit(&mut child);
    let line = s.first_log_line();
    assert!(status.success(), "{status:?}");
    assert_eq!(
        logged(&line, "pid"),
        pid_of(&child),
        "exec keeps the pid: no pod in between: {line}"
    );
    assert!(line.contains(r#""argv":["--model","x"]"#), "{line}");
    assert!(
        !line.contains("CRYOPOD_POD") && !line.contains("CRYOPOD_AGENT"),
        "{line}"
    );
}

#[test]
fn pass_through_for_one_shot_flags_on_a_terminal() {
    for args in [
        &["-p", "hi"][..],
        &["--print=json"],
        &["-v"],
        &["--version"],
        &["-V"],
        &["-h"],
    ] {
        let s = Scratch::new();
        let pty = Pty::new();
        let mut cmd_args = vec!["run", "claude"];
        cmd_args.extend_from_slice(args);
        let mut child = pty.spawn(s.cmd(&cmd_args));
        let line = s.first_log_line();
        assert_eq!(
            logged(&line, "pid"),
            pid_of(&child),
            "{args:?} should pass through: {line}"
        );
        let _ = kill(Pid::from_raw(pid_of(&child)), Signal::SIGKILL);
        wait_exit(&mut child);
    }
}

#[test]
fn pass_through_for_unsupported_agent_on_a_terminal() {
    let s = Scratch::new();
    let pty = Pty::new();
    let mut child = pty.spawn(s.cmd(&["run", "notanagent"]));
    let line = s.first_log_line();
    assert_eq!(logged(&line, "pid"), pid_of(&child), "{line}");
    let _ = kill(Pid::from_raw(pid_of(&child)), Signal::SIGKILL);
    wait_exit(&mut child);
}

/// Starts a pod around the echoing fake agent; returns it with the agent's pid once READY.
fn start_pod(s: &Scratch, pty: &Pty, args: &[&str]) -> (Child, i32) {
    let mut cmd = s.cmd(&[&["run", "claude"][..], args].concat());
    cmd.env("FAKE_ECHO", "1");
    let child = pty.spawn(cmd);
    pty.wait_for("READY");
    let line = s.first_log_line();
    let agent = logged(&line, "pid");
    assert_ne!(
        agent,
        pid_of(&child),
        "the agent must run under a pod: {line}"
    );
    assert_eq!(logged(&line, "ppid"), pid_of(&child), "{line}");
    (child, agent)
}

#[test]
fn pod_proxies_keys_resizes_and_exits_with_agent() {
    let s = Scratch::new();
    let pty = Pty::new();
    let before = pty.termios();
    assert!(is_cooked(&before), "a new pty starts cooked");
    let (mut child, agent) = start_pod(&s, &pty, &["--model", "x"]);
    let line = s.first_log_line();
    assert!(line.contains(r#""argv":["--model","x"]"#), "{line}");
    assert!(
        !line.contains("CRYOPOD_POD") && !line.contains("CRYOPOD_AGENT"),
        "the pod strips its env from the agent: {line}"
    );
    assert!(!is_cooked(&pty.termios()), "the pod holds the terminal raw");
    let ps = Command::new("ps")
        .args(["-o", "args=", "-p", &pid_of(&child).to_string()])
        .output()
        .expect("run ps");
    assert_eq!(
        String::from_utf8_lossy(&ps.stdout).trim(),
        "claude --model x",
        "the pod runs as the agent's name (herdr finds agents by process name)"
    );

    pty.master
        .try_clone()
        .unwrap()
        .write_all(b"hello-pod")
        .unwrap();
    pty.wait_for("hello-pod");

    pty.resize(40, 100);
    kill(Pid::from_raw(pid_of(&child)), Signal::SIGWINCH).unwrap();
    s.wait_log(r#"{"winsize":[40,100]}"#);

    kill(Pid::from_raw(agent), Signal::SIGTERM).unwrap(); // the fake agent exits 0
    let status = wait_exit(&mut child);
    assert_eq!(status.code(), Some(0), "{status:?}");
    assert_restored(&pty.termios(), &before);
}

/// The pod must not sit out the 2 s drain wait when the agent's output already ended.
#[test]
fn pod_exits_promptly_after_agent() {
    for _ in 0..3 {
        let s = Scratch::new();
        let pty = Pty::new();
        let (mut child, agent) = start_pod(&s, &pty, &[]);
        let killed = Instant::now();
        kill(Pid::from_raw(agent), Signal::SIGKILL).unwrap();
        wait_exit(&mut child);
        let took = killed.elapsed();
        assert!(
            took < Duration::from_secs(1),
            "pod exited {took:?} after the agent"
        );
    }
}

#[test]
fn pod_exit_code_is_128_plus_agent_signal() {
    let s = Scratch::new();
    let pty = Pty::new();
    let (mut child, agent) = start_pod(&s, &pty, &[]);
    kill(Pid::from_raw(agent), Signal::SIGKILL).unwrap();
    assert_eq!(wait_exit(&mut child).code(), Some(137));
    assert!(is_cooked(&pty.termios()));
}

#[test]
fn pod_forwards_sigterm_and_exits_143() {
    let s = Scratch::new();
    let pty = Pty::new();
    let (mut child, agent) = start_pod(&s, &pty, &[]);
    kill(Pid::from_raw(pid_of(&child)), Signal::SIGTERM).unwrap();
    assert_eq!(wait_exit(&mut child).code(), Some(143));
    assert!(
        kill(Pid::from_raw(agent), None).is_err(),
        "the agent got the SIGTERM and exited"
    );
    assert!(is_cooked(&pty.termios()));
}

#[test]
fn panic_restores_terminal() {
    let s = Scratch::new();
    let pty = Pty::new();
    let before = pty.termios();
    let mut cmd = s.cmd(&["run", "claude"]);
    cmd.env("CRYOPOD_TEST_PANIC", "1");
    let mut child = pty.spawn(cmd);
    let status = wait_exit(&mut child);
    assert_eq!(
        status.signal(),
        Some(nix::libc::SIGABRT),
        "panic = abort: {status:?}"
    );
    pty.wait_for("CRYOPOD_TEST_PANIC is set");
    assert_restored(&pty.termios(), &before);
}
