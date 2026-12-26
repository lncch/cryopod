//! Black-box tests of `version` and `run` (pass-through and the pod) against the e2e fake agent.
//! Unix only: they need a PTY, `nix`, and Go to build the fake agent.
#![cfg(unix)]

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

use nix::fcntl::{fcntl, FcntlArg, FdFlag, OFlag};
use nix::pty::{openpty, Winsize};
use nix::sys::signal::{kill, Signal};
use nix::sys::termios::{tcgetattr, LocalFlags, Termios};
use nix::unistd::Pid;

const BIN: &str = env!("CARGO_BIN_EXE_cryopod");
const WAIT: Duration = Duration::from_secs(10);

/// Creates an executable `dst` as a copy of `src`, made by a `cp` child process. On Linux,
/// exec fails with ETXTBSY while any process holds the file open for writing, and a file
/// written by this test process can be held by a child another test thread forks at that
/// moment. Only the short-lived `cp` ever opens `dst` for writing here.
fn copy_exe(src: &Path, dst: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let ok = Command::new("cp")
        .arg(src)
        .arg(dst)
        .status()
        .expect("run cp")
        .success();
    assert!(ok, "cp {} {} failed", src.display(), dst.display());
    fs::set_permissions(dst, fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// Builds the Go fake agent once, as `<tmp>/fakebin/claude`, plus `notanagent`, `copilot`,
/// `crush`, `gemini` and `opencode` links to it.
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
        for name in ["notanagent", "copilot", "crush", "gemini", "opencode"] {
            let link = dir.join(name);
            let _ = fs::remove_file(&link);
            symlink(dir.join("claude"), &link).expect("link the fake agent");
        }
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
        self.cmd_of(Path::new(BIN), args)
    }

    /// Like [`Scratch::cmd`], running the cryopod binary at `bin`.
    fn cmd_of(&self, bin: &Path, args: &[&str]) -> Command {
        let mut cmd = Command::new(bin);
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

/// The pod's id, once its pod file exists. The agent can print READY before the pod writes
/// the file, and a command sent in that gap finds no pod.
fn pod_id(s: &Scratch, child: &Child) -> String {
    let id = pid_of(child).to_string();
    let file = s.dir.join("state/pods").join(format!("{id}.json"));
    let deadline = Instant::now() + WAIT;
    while !file.exists() {
        assert!(Instant::now() < deadline, "the pod file never appeared");
        thread::sleep(Duration::from_millis(10));
    }
    id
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

/// Where the pod is when the test hook makes its loop panic.
enum PanicWhen {
    Awake,
    /// Frozen with `wake_on_focus = true`, so focus reporting is on.
    FrozenWithFocus,
}

/// Starts a pod with the panic hook armed, puts it in `when`, then sends a key so the loop
/// panics. Returns the pod's id and everything the terminal showed.
fn panic_pod(s: &Scratch, pty: &Pty, when: &PanicWhen) -> (i32, String) {
    if matches!(when, PanicWhen::FrozenWithFocus) {
        let cfg = s.dir.join("home/.config/cryopod");
        fs::create_dir_all(&cfg).expect("create config dir");
        fs::write(cfg.join("config.toml"), "wake_on_focus = true\n").expect("write config");
    }
    let mut cmd = s.cmd(&["run", "claude"]);
    cmd.env("CRYOPOD_TEST_PANIC", "1");
    let mut child = pty.spawn(cmd);
    pty.wait_for("READY");
    let agent = logged(&s.first_log_line(), "pid");
    let id = pid_of(&child);
    assert!(!is_cooked(&pty.termios()), "the pod holds the terminal raw");
    // The pod saves its file just after it starts the agent, so READY can come first.
    let pod_file = s.dir.join(format!("state/pods/{id}.json"));
    let deadline = Instant::now() + WAIT;
    while !pod_file.exists() {
        assert!(Instant::now() < deadline, "no pod file");
        thread::sleep(Duration::from_millis(20));
    }
    if matches!(when, PanicWhen::FrozenWithFocus) {
        let out = cli(s, &["freeze", &id.to_string(), "--force"]);
        assert!(out.contains("frozen"), "freeze: {out}");
        pty.wait_for("\x1b[?1004h");
    }
    pty.master
        .try_clone()
        .expect("clone pty master")
        .write_all(b"k")
        .expect("send a key");
    let status = wait_exit(&mut child);
    let _ = kill(Pid::from_raw(agent), Signal::SIGKILL);
    assert_eq!(
        status.signal(),
        Some(nix::libc::SIGABRT),
        "panic = abort: {status:?}"
    );
    pty.wait_for("CRYOPOD_TEST_PANIC is set");
    (id, pty.output())
}

/// After a panic: `stty -a` shows icanon and echo, the pod's file and socket are gone, and
/// `list` no longer shows it.
fn assert_cleaned_up_after_panic(s: &Scratch, pty: &Pty, before: &Termios, id: i32) {
    assert_restored(&pty.termios(), before);
    let stty = Command::new("stty")
        .arg("-a")
        .stdin(Stdio::from(pty.slave.try_clone().expect("clone pty slave")))
        .output()
        .expect("run stty");
    let text = String::from_utf8_lossy(&stty.stdout);
    let words: Vec<&str> = text.split_whitespace().collect();
    assert!(
        words.contains(&"icanon") && words.contains(&"echo"),
        "stty -a after the panic: {text}"
    );
    let pods = s.dir.join("state/pods");
    for f in [format!("{id}.json"), format!("{id}.sock")] {
        assert!(!pods.join(&f).exists(), "{f} left behind after the panic");
    }
    let list = cli(s, &["list"]);
    assert!(list.starts_with("No pods."), "list after the panic: {list}");
}

/// Review Focus 2: a panic inside the pod's event loop (forced by a test-only env hook on the
/// first key) aborts, and the panic hook puts the terminal back: `stty -a` shows icanon and
/// echo. The hook also removes the pod's file and socket.
#[test]
fn panic_in_the_loop_restores_terminal() {
    let s = Scratch::new();
    let pty = Pty::new();
    let before = pty.termios();
    let (id, _) = panic_pod(&s, &pty, &PanicWhen::Awake);
    assert_cleaned_up_after_panic(&s, &pty, &before, id);
}

/// A panic while frozen with `wake_on_focus` turns focus reporting off, as Go's deferred
/// `focusOff` did, so the shell after the pod gets no focus reports.
#[test]
fn panic_while_frozen_turns_focus_reporting_off() {
    let s = Scratch::new();
    let pty = Pty::new();
    let before = pty.termios();
    let (id, out) = panic_pod(&s, &pty, &PanicWhen::FrozenWithFocus);
    let on = out
        .rfind("\x1b[?1004h")
        .expect("focus reporting was never on");
    assert!(
        out[on..].contains("\x1b[?1004l"),
        "focus reporting left on after the panic; tail: {:?}",
        &out[on..]
    );
    assert_cleaned_up_after_panic(&s, &pty, &before, id);
}

/// SIGINT and SIGQUIT sent to the pod are ignored: the pod and the agent live on, the terminal
/// stays raw and keys still reach the agent.
#[test]
fn sigint_and_sigquit_leave_pod_agent_and_raw_mode() {
    let s = Scratch::new();
    let pty = Pty::new();
    let (mut child, agent) = start_pod(&s, &pty, &[]);
    for sig in [Signal::SIGINT, Signal::SIGQUIT] {
        kill(Pid::from_raw(pid_of(&child)), sig).unwrap();
    }
    thread::sleep(Duration::from_millis(300));
    assert!(child.try_wait().unwrap().is_none(), "the pod exited");
    assert!(kill(Pid::from_raw(agent), None).is_ok(), "the agent died");
    assert!(!is_cooked(&pty.termios()), "the terminal left raw mode");
    pty.master
        .try_clone()
        .unwrap()
        .write_all(b"still-here")
        .unwrap();
    pty.wait_for("still-here");
    kill(Pid::from_raw(pid_of(&child)), Signal::SIGTERM).unwrap();
    assert_eq!(wait_exit(&mut child).code(), Some(143));
}

/// Sets `O_NONBLOCK` on the terminal's open file, which the pod's stdin and stdout share.
fn set_nonblocking(fd: &OwnedFd) {
    let fl = OFlag::from_bits_retain(fcntl(fd, FcntlArg::F_GETFL).expect("F_GETFL"));
    fcntl(fd, FcntlArg::F_SETFL(fl | OFlag::O_NONBLOCK)).expect("F_SETFL");
}

fn is_nonblocking(fd: &OwnedFd) -> bool {
    OFlag::from_bits_retain(fcntl(fd, FcntlArg::F_GETFL).expect("F_GETFL"))
        .contains(OFlag::O_NONBLOCK)
}

/// A terminal left non-blocking (Node CLIs can do this) must not end the pod, at start or mid
/// session: a read or write that would block waits instead (v0.2.1's poller coped too).
#[test]
fn pod_survives_a_non_blocking_terminal() {
    let s = Scratch::new();
    let pty = Pty::new();
    set_nonblocking(&pty.slave);
    let (mut child, agent) = start_pod(&s, &pty, &[]);
    assert!(
        !is_nonblocking(&pty.slave),
        "the pod clears O_NONBLOCK at start"
    );
    let mut keys = pty.master.try_clone().unwrap();
    keys.write_all(b"before-flip").unwrap();
    pty.wait_for("before-flip");

    set_nonblocking(&pty.slave);
    for word in ["after-flip-1", "after-flip-2"] {
        keys.write_all(word.as_bytes()).unwrap();
        pty.wait_for(word);
        // the reader loops back to a read that would block
        thread::sleep(Duration::from_millis(300));
        assert!(
            child.try_wait().unwrap().is_none(),
            "the pod exited on a non-blocking terminal"
        );
    }
    assert!(kill(Pid::from_raw(agent), None).is_ok(), "the agent died");
    kill(Pid::from_raw(agent), Signal::SIGTERM).unwrap(); // the fake agent exits 0
    assert_eq!(wait_exit(&mut child).code(), Some(0));
}

/// `cryopod <args>` run to completion with the scratch environment; returns stdout.
fn cli(s: &Scratch, args: &[&str]) -> String {
    let out = s
        .cmd(args)
        .stdin(Stdio::null())
        .output()
        .expect("run cryopod");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The number of agent starts in the fake log.
fn starts(s: &Scratch) -> usize {
    fs::read_to_string(s.log())
        .unwrap_or_default()
        .lines()
        .filter(|l| l.contains(r#""argv":"#))
        .count()
}

fn wait_starts(s: &Scratch, n: usize) {
    let deadline = Instant::now() + WAIT;
    while starts(s) < n {
        assert!(Instant::now() < deadline, "only {} agent starts", starts(s));
        thread::sleep(Duration::from_millis(20));
    }
}

/// The frozen screen from the reset sequence through its last 3 spaces, masked like
/// tests/golden/README.md rule 1 (the time and the memory figure).
fn frozen_screen(out: &str) -> String {
    const TAIL: &str = "(q: stay closed)\r\n\r\n   ";
    let i = out
        .rfind("\x1b[?1049l\x1b[?25h")
        .expect("no reset sequence");
    let j = out.rfind(TAIL).expect("no frozen screen tail");
    let mut s = out[i..j + TAIL.len()].to_owned();
    let at = s.find("Frozen at ").expect("no time line") + "Frozen at ".len();
    let when: Vec<char> = s[at..].chars().take(9).collect();
    assert!(
        when[0].is_ascii_uppercase()
            && when[1..3].iter().all(char::is_ascii_lowercase)
            && when[3] == ' '
            && when[4..6].iter().all(char::is_ascii_digit)
            && when[6] == ':'
            && when[7..9].iter().all(char::is_ascii_digit),
        "time shape: {when:?}"
    );
    s.replace_range(at..at + 9, "<DAY HH:MM>");
    let mb = s.find("about ").expect("no memory figure") + "about ".len();
    let digits = s[mb..].chars().take_while(char::is_ascii_digit).count();
    assert!(digits > 0 && s[mb + digits..].starts_with(" MB"), "{s:?}");
    s.replace_range(mb..mb + digits, "<N>");
    s
}

/// Review Focus 3: a non-ASCII session title round-trips through the pod file, draws the frozen
/// screen exactly like the golden (title swapped), and keeps `list` columns aligned.
#[test]
fn arabic_title_round_trips_draws_and_aligns() {
    const TITLE: &str = "حنش dev";
    let s = Scratch::new();
    let pty = Pty::new();
    let mut child = pty.spawn(s.cmd(&["run", "claude", "-n", TITLE]));
    pty.wait_for("READY");
    let agent = logged(&s.first_log_line(), "pid");
    // The fake agent always names its session "fake chat"; rename it as `claude -n` would.
    let sess = s.dir.join("claude/sessions").join(format!("{agent}.json"));
    let mut v: serde_json::Value = serde_json::from_slice(&fs::read(&sess).unwrap()).unwrap();
    v["name"] = TITLE.into();
    fs::write(&sess, serde_json::to_vec(&v).unwrap()).unwrap();

    let id = pod_id(&s, &child);
    let out = cli(&s, &["freeze", &id, "--force"]);
    assert!(out.contains("frozen"), "freeze: {out}");
    assert!(
        out.contains(&format!("({TITLE})")),
        "freeze names the title: {out}"
    );
    pty.wait_for("(q: stay closed)\r\n\r\n   ");
    let golden = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/frozen_screen.bin"),
    )
    .unwrap()
    .replace("fake chat", TITLE);
    assert_eq!(frozen_screen(&pty.output()), golden);

    let raw = fs::read_to_string(s.dir.join(format!("state/pods/{id}.json"))).unwrap();
    assert!(!raw.contains("\\u"), "pod file escapes non-ASCII: {raw}");
    let pod: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(pod["title"], TITLE, "{raw}");
    assert_eq!(pod["args"], serde_json::json!(["-n", TITLE]), "{raw}");
    let listed: serde_json::Value = serde_json::from_str(&cli(&s, &["list", "--json"])).unwrap();
    assert_eq!(listed[0]["title"], TITLE);

    let list = cli(&s, &["list"]);
    let mut lines = list.lines();
    let header = lines.next().unwrap();
    let row = lines.next().unwrap();
    let col = |line: &str, needle: &str| line[..line.find(needle).unwrap()].chars().count();
    assert!(row.ends_with(&format!("  {TITLE}")), "{list}");
    assert_eq!(col(row, TITLE), col(header, "TITLE"), "{list}");
    assert_eq!(col(row, "frozen"), col(header, "STATE"), "{list}");

    kill(Pid::from_raw(pid_of(&child)), Signal::SIGTERM).unwrap();
    assert_eq!(wait_exit(&mut child).code(), Some(143));
}

/// Review Focus 4: `brew upgrade` deletes the running binary. A pod started from a copy that is
/// then deleted still freezes and thaws: thaw starts only the agent.
#[test]
fn freeze_and_thaw_after_the_binary_is_deleted() {
    let s = Scratch::new();
    let pty = Pty::new();
    let copy = s.dir.join("cp/cryopod");
    fs::create_dir_all(copy.parent().unwrap()).unwrap();
    copy_exe(Path::new(BIN), &copy);
    let mut child = pty.spawn(s.cmd_of(&copy, &["run", "claude"]));
    pty.wait_for("READY");
    fs::remove_file(&copy).unwrap();

    let id = pod_id(&s, &child);
    let out = cli(&s, &["freeze", &id, "--force"]);
    assert!(out.contains("frozen"), "freeze: {out}");
    pty.wait_for("Press any key to thaw");
    let out = cli(&s, &["thaw", &id]);
    assert!(out.contains("thawed"), "thaw: {out}");
    wait_starts(&s, 2);
    let second = fs::read_to_string(s.log()).unwrap();
    assert!(second.contains(r#""argv":["--resume","#), "{second}");

    kill(Pid::from_raw(pid_of(&child)), Signal::SIGTERM).unwrap();
    assert_eq!(wait_exit(&mut child).code(), Some(143));
}

/// A command sent the moment the pod file appears must find the socket: the pod binds it
/// before it starts the agent and writes the file.
#[test]
fn pod_socket_is_bound_before_the_pod_file_appears() {
    for _ in 0..5 {
        let s = Scratch::new();
        let pty = Pty::new();
        let mut child = pty.spawn(s.cmd(&["run", "claude"]));
        let file = s
            .dir
            .join("state/pods")
            .join(format!("{}.json", pid_of(&child)));
        let deadline = Instant::now() + WAIT;
        let text = loop {
            if let Ok(t) = fs::read_to_string(&file) {
                break t;
            }
            assert!(Instant::now() < deadline, "the pod file never appeared");
        };
        let pod: serde_json::Value = serde_json::from_str(&text).expect("pod file is JSON");
        let sock = pod["socket"].as_str().expect("pod file names its socket");
        assert!(
            Path::new(sock).exists(),
            "the pod file appeared before its socket was bound"
        );
        pty.wait_for("READY");
        kill(Pid::from_raw(pid_of(&child)), Signal::SIGTERM).unwrap();
        assert_eq!(wait_exit(&mut child).code(), Some(143));
    }
}

/// When the agent cannot start and `wake_on_focus` is on, the pod still writes focus-off, as
/// Go's deferred `focusOff` did (no agent running counts as frozen there).
#[test]
fn start_failure_with_wake_on_focus_turns_focus_reporting_off() {
    let s = Scratch::new();
    let cfg = s.dir.join("home/.config/cryopod");
    fs::create_dir_all(&cfg).expect("create config dir");
    fs::write(cfg.join("config.toml"), "wake_on_focus = true\n").expect("write config");
    // found on PATH, but exec fails: its interpreter does not exist
    let bin = s.dir.join("badbin");
    fs::create_dir_all(&bin).expect("create badbin");
    fs::write(bin.join("claude.src"), "#!/nonexistent/interpreter\n").expect("write claude");
    copy_exe(&bin.join("claude.src"), &bin.join("claude"));
    let pty = Pty::new();
    let mut cmd = s.cmd(&["run", "claude"]);
    cmd.env("PATH", format!("{}:/usr/bin:/bin", bin.display()));
    let mut child = pty.spawn(cmd);
    assert_eq!(wait_exit(&mut child).code(), Some(1));
    pty.wait_for("cryopod: start claude:");
    pty.wait_for("\x1b[?1004l");
    let out = pty.output();
    let at = out.find("cryopod: start claude:").expect("start error");
    assert!(
        out[at..].contains("\x1b[?1004l"),
        "focus-off must follow the start error: {out:?}"
    );
}

/// Whether the fake log has an input line after the agent's `n`th start.
fn input_after_start(s: &Scratch, n: usize, needle: &str) -> bool {
    let log = fs::read_to_string(s.log()).unwrap_or_default();
    let mut seen = 0;
    for line in log.lines() {
        if line.contains(r#""argv":"#) {
            seen += 1;
        } else if seen >= n && line.contains(r#""input":"#) && line.contains(needle) {
            return true;
        }
    }
    false
}

/// Keys typed while a freeze waits for a slow agent to exit are not lost: the exit freezes the
/// pod and the held keys thaw it. They used to go to the dying agent, and the pod ended.
#[test]
fn keys_typed_while_a_freeze_waits_thaw_with_them() {
    let s = Scratch::new();
    let pty = Pty::new();
    let mut cmd = s.cmd(&["run", "claude"]);
    // exits 3 s after the SIGTERM: after the 2 s wait, before the freeze lapses at 4 s
    cmd.env("FAKE_TERM_DELAY", "3s")
        .env("CRYOPOD_TERM_WAIT", "2s");
    let mut child = pty.spawn(cmd);
    pty.wait_for("READY");
    let id = pod_id(&s, &child);
    let out = cli(&s, &["freeze", &id, "--force"]);
    assert!(out.contains("did not exit within 2 s"), "freeze: {out}");
    pty.master
        .try_clone()
        .unwrap()
        .write_all(b"held-keys")
        .unwrap();
    wait_starts(&s, 2);
    let deadline = Instant::now() + WAIT;
    while !input_after_start(&s, 2, "held-keys") {
        assert!(
            Instant::now() < deadline,
            "the held keys never reached the thawed agent: {:?}",
            fs::read_to_string(s.log())
        );
        thread::sleep(Duration::from_millis(20));
    }
    assert!(child.try_wait().unwrap().is_none(), "the pod ended");
    kill(Pid::from_raw(pid_of(&child)), Signal::SIGTERM).unwrap();
    assert_eq!(wait_exit(&mut child).code(), Some(143));
}

/// Terminal reports (focus, color scheme, cursor) that come in while a freeze waits are not
/// keys: the exit must leave the pod frozen.
#[test]
fn reports_while_a_freeze_waits_do_not_thaw() {
    let s = Scratch::new();
    let pty = Pty::new();
    let mut cmd = s.cmd(&["run", "claude"]);
    cmd.env("FAKE_TERM_DELAY", "3s")
        .env("CRYOPOD_TERM_WAIT", "2s");
    let mut child = pty.spawn(cmd);
    pty.wait_for("READY");
    let id = pod_id(&s, &child);
    let out = cli(&s, &["freeze", &id, "--force"]);
    assert!(out.contains("did not exit within 2 s"), "freeze: {out}");
    pty.master
        .try_clone()
        .unwrap()
        .write_all(b"\x1b[O\x1b[I\x1b[?997;1n\x1b[12;40R")
        .unwrap();
    pty.wait_for("Press any key to thaw");
    thread::sleep(Duration::from_secs(1));
    assert_eq!(starts(&s), 1, "a report thawed the pod");
    kill(Pid::from_raw(pid_of(&child)), Signal::SIGTERM).unwrap();
    wait_exit(&mut child);
}

/// Keys queued at a thaw go out once the agent is ready even while more keys keep coming (a
/// held key repeats every ~30 ms). They used to wait until the typing paused for 50 ms.
#[test]
fn queued_wake_keys_flow_while_typing_continues() {
    let s = Scratch::new();
    let pty = Pty::new();
    let mut child = pty.spawn(s.cmd(&["run", "claude"]));
    pty.wait_for("READY");
    let id = pod_id(&s, &child);
    let out = cli(&s, &["freeze", &id, "--force"]);
    assert!(out.contains("frozen"), "freeze: {out}");
    pty.wait_for("Press any key to thaw");
    let mut keys = pty.master.try_clone().unwrap();
    let start = Instant::now();
    let mut delivered = false;
    while start.elapsed() < Duration::from_secs(4) {
        keys.write_all(b"k").unwrap();
        thread::sleep(Duration::from_millis(20));
        if input_after_start(&s, 2, "k") {
            delivered = true;
            break;
        }
    }
    assert!(
        delivered,
        "no queued key reached the agent while typing went on for 4 s"
    );
    kill(Pid::from_raw(pid_of(&child)), Signal::SIGTERM).unwrap();
    assert_eq!(wait_exit(&mut child).code(), Some(143));
}

/// A `freeze --dry-run` reads ps and the session store off the pod's loop, so keys typed
/// meanwhile reach the agent at once. They used to wait for the whole check.
#[test]
fn a_slow_check_does_not_block_typing() {
    let s = Scratch::new();
    let pty = Pty::new();
    let mut cmd = s.cmd(&["run", "claude"]);
    cmd.env("FAKE_ECHO", "1")
        .env("CRYOPOD_TEST_GATHER_DELAY", "2s");
    let mut child = pty.spawn(cmd);
    pty.wait_for("READY");
    let id = pod_id(&s, &child);
    thread::scope(|scope| {
        let check = scope.spawn(|| cli(&s, &["freeze", &id, "--dry-run"]));
        thread::sleep(Duration::from_millis(300));
        let typed = Instant::now();
        pty.master
            .try_clone()
            .unwrap()
            .write_all(b"zq-echo")
            .unwrap();
        pty.wait_for("zq-echo");
        assert!(
            typed.elapsed() < Duration::from_secs(1),
            "the echo took {:?} while a check ran",
            typed.elapsed()
        );
        let out = check.join().unwrap();
        assert!(out.contains(&id), "check: {out}");
    });
    kill(Pid::from_raw(pid_of(&child)), Signal::SIGTERM).unwrap();
    assert_eq!(wait_exit(&mut child).code(), Some(143));
}

/// The argv of agent start `n` (0-based) in the fake log.
fn start_argv(s: &Scratch, n: usize) -> Vec<String> {
    let log = fs::read_to_string(s.log()).unwrap_or_default();
    let line = log
        .lines()
        .filter(|l| l.contains(r#""argv":"#))
        .nth(n)
        .unwrap_or_else(|| panic!("no start {n} in {log}"));
    let v: serde_json::Value = serde_json::from_str(line).expect("a log line is JSON");
    serde_json::from_value(v["argv"].clone()).expect("argv is a list of strings")
}

/// Copilot's first start in a pod names a new session (`--session-id <uuid>`), which the pod
/// file records; the thaw resumes that same id and adds no second one.
#[test]
fn copilot_pod_presets_its_session_id_once() {
    let s = Scratch::new();
    let pty = Pty::new();
    let mut child = pty.spawn(s.cmd(&["run", "copilot", "--model", "gpt-5"]));
    pty.wait_for("READY");
    let first = start_argv(&s, 0);
    assert_eq!(first.len(), 4, "{first:?}");
    assert_eq!(
        &first[..3],
        ["--model", "gpt-5", "--session-id"],
        "{first:?}"
    );
    let uuid = first[3].clone();
    assert_eq!(uuid.len(), 36, "{first:?}");
    let id = pod_id(&s, &child);
    let pod: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(s.dir.join("state/pods").join(format!("{id}.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(pod["args"], serde_json::json!(first), "{pod}");

    let out = cli(&s, &["freeze", &id, "--force"]);
    assert!(out.contains("frozen"), "freeze: {out}");
    pty.wait_for("Press any key to thaw");
    let out = cli(&s, &["thaw", &id]);
    assert!(out.contains("thawed"), "thaw: {out}");
    wait_starts(&s, 2);
    assert_eq!(
        start_argv(&s, 1),
        ["--model", "gpt-5", "--session-id", uuid.as_str()],
        "the thaw resumes the preset id"
    );
    kill(Pid::from_raw(pid_of(&child)), Signal::SIGTERM).unwrap();
    assert_eq!(wait_exit(&mut child).code(), Some(143));
}

/// A user who names the session keeps their own args: no preset id.
#[test]
fn copilot_pod_keeps_a_named_session() {
    const SID: &str = "11111111-1111-4111-8111-111111111111";
    let s = Scratch::new();
    let pty = Pty::new();
    let mut child = pty.spawn(s.cmd(&["run", "copilot", "--session-id", SID]));
    pty.wait_for("READY");
    assert_eq!(start_argv(&s, 0), ["--session-id", SID]);
    kill(Pid::from_raw(pid_of(&child)), Signal::SIGTERM).unwrap();
    assert_eq!(wait_exit(&mut child).code(), Some(143));
}

/// Review r1 #1: what a terminal sends by itself (capability replies, focus reports) is not
/// the user's first key. Crush writes its session on the first prompt, so a session born in
/// the project while nobody typed into the pod is another run's (a script's `crush run`),
/// and the pod must not freeze into it.
#[test]
fn crush_pod_terminal_replies_are_not_a_first_key() {
    const GHOSTTY: &[u8] = b"\x1b[I\x1bP>|ghostty 1.4.0\x1b\\\x1b[?5u\x1b[?62;22;52c\x1b[?2026;2$y\x1b_Gi=31;OK\x1b\\\x1b[6;41;17t\x1b[?1016;2$y\x1b[?62;22;52c\x1b[O";
    let s = Scratch::new();
    let proj = s.dir.join("proj");
    fs::create_dir_all(proj.join(".crush")).unwrap();
    let db = rusqlite::Connection::open(proj.join(".crush/crush.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, parent_session_id TEXT, title TEXT NOT NULL,
         message_count INTEGER NOT NULL DEFAULT 0, updated_at INTEGER NOT NULL, created_at INTEGER NOT NULL)",
    )
    .unwrap();
    let pty = Pty::new();
    let mut cmd = s.cmd(&["run", "crush"]);
    cmd.current_dir(&proj);
    let mut child = pty.spawn(cmd);
    pty.wait_for("READY");
    pty.master.try_clone().unwrap().write_all(GHOSTTY).unwrap();
    s.wait_log("ghostty");
    // a script's one-shot run writes its session now
    db.execute(
        "INSERT INTO sessions VALUES ('11111111-1111-4111-8111-111111111111', NULL, 'script', 2,
         strftime('%s','now'), strftime('%s','now'))",
        [],
    )
    .unwrap();
    let id = pod_id(&s, &child);
    let out = cli(&s, &["freeze", &id, "--force"]);
    assert!(
        out.contains("session id: ambiguous") && !out.contains("frozen"),
        "froze into another run's session: {out}"
    );
    kill(Pid::from_raw(pid_of(&child)), Signal::SIGTERM).unwrap();
    assert_eq!(wait_exit(&mut child).code(), Some(143));
}

/// Review r2 #2 (rule of review r4): keys that send no prompt (Ctrl+L, a draft cleared with
/// Ctrl+U, then an Enter on the pristine line) open no prompt gate: a script's session born
/// after them is still not taken.
#[test]
fn crush_pod_keys_without_a_prompt_are_not_a_first_prompt() {
    let s = Scratch::new();
    let proj = s.dir.join("proj");
    fs::create_dir_all(proj.join(".crush")).unwrap();
    let db = rusqlite::Connection::open(proj.join(".crush/crush.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, parent_session_id TEXT, title TEXT NOT NULL,
         message_count INTEGER NOT NULL DEFAULT 0, updated_at INTEGER NOT NULL, created_at INTEGER NOT NULL)",
    )
    .unwrap();
    let pty = Pty::new();
    let mut cmd = s.cmd(&["run", "crush"]);
    cmd.current_dir(&proj);
    let mut child = pty.spawn(cmd);
    pty.wait_for("READY");
    pty.master
        .try_clone()
        .unwrap()
        .write_all(b"\x0cdraft\x15\r")
        .unwrap();
    s.wait_log("draft");
    db.execute(
        "INSERT INTO sessions VALUES ('11111111-1111-4111-8111-111111111111', NULL, 'script', 2,
         strftime('%s','now'), strftime('%s','now'))",
        [],
    )
    .unwrap();
    let id = pod_id(&s, &child);
    let out = cli(&s, &["freeze", &id, "--force"]);
    assert!(
        out.contains("session id: ambiguous") && !out.contains("frozen"),
        "froze into another run's session: {out}"
    );
    kill(Pid::from_raw(pid_of(&child)), Signal::SIGTERM).unwrap();
    assert_eq!(wait_exit(&mut child).code(), Some(143));
}

/// Review r3 #1: a first prompt whose text cryopod cannot see (a paste) still opens the prompt
/// gate, so the pod's own session is a candidate: with a script's session born later, both
/// are, and the pod refuses (review r4 #4: the refusal itself is asserted).
#[test]
fn crush_pod_unknown_first_prompt_keeps_its_own_session_a_candidate() {
    let s = Scratch::new();
    let proj = s.dir.join("proj");
    fs::create_dir_all(proj.join(".crush")).unwrap();
    let db = rusqlite::Connection::open(proj.join(".crush/crush.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, parent_session_id TEXT, title TEXT NOT NULL,
         message_count INTEGER NOT NULL DEFAULT 0, updated_at INTEGER NOT NULL, created_at INTEGER NOT NULL)",
    )
    .unwrap();
    let pty = Pty::new();
    let mut cmd = s.cmd(&["run", "crush"]);
    cmd.current_dir(&proj);
    let mut child = pty.spawn(cmd);
    pty.wait_for("READY");
    let mut keys = pty.master.try_clone().unwrap();
    keys.write_all(b"\x1b[200~fix bug\x1b[201~\r").unwrap();
    s.wait_log("fix bug");
    // the pod's own session, from that pasted prompt
    db.execute(
        "INSERT INTO sessions VALUES ('11111111-1111-4111-8111-111111111111', NULL, 'mine', 2,
         strftime('%s','now'), strftime('%s','now'))",
        [],
    )
    .unwrap();
    // past the 2 s slack, a plain line (say, a cancelled second prompt) writes nothing
    thread::sleep(Duration::from_secs(3));
    keys.write_all(b"check tests\r").unwrap();
    s.wait_log("check tests");
    db.execute(
        "INSERT INTO sessions VALUES ('22222222-2222-4222-8222-222222222222', NULL, 'script', 2,
         strftime('%s','now'), strftime('%s','now'))",
        [],
    )
    .unwrap();
    let id = pod_id(&s, &child);
    let out = cli(&s, &["freeze", &id, "--force"]);
    assert!(
        out.contains("2 crush sessions started") && !out.contains("frozen"),
        "froze into the script's session: {out}"
    );
    kill(Pid::from_raw(pid_of(&child)), Signal::SIGTERM).unwrap();
    assert_eq!(wait_exit(&mut child).code(), Some(143));
}

/// Ticks keep coming while a freeze gathers its facts. A tick's gather must not start then and
/// finish first, or the freeze answers "try again" (the pin test hit this about 1 run in 10).
/// Replaces review r3 #4's `stale_freeze_facts_do_not_freeze`, which wanted "try again" here.
/// The socket serves one request at a time, so with ticks waiting no newer facts can come.
#[test]
fn a_tick_during_a_freeze_does_not_refuse_it() {
    let s = Scratch::new();
    let pty = Pty::new();
    let mut cmd = s.cmd(&["run", "claude"]);
    cmd.env("CRYOPOD_TICK", "200ms")
        .env("CRYOPOD_TEST_CONTROL_GATHER_DELAY", "1500ms");
    let mut child = pty.spawn(cmd);
    pty.wait_for("READY");
    let id = pod_id(&s, &child);
    let out = cli(&s, &["freeze", &id, "--force"]);
    assert!(out.contains("frozen"), "freeze: {out}");
    pty.wait_for("Press any key to thaw");
    kill(Pid::from_raw(pid_of(&child)), Signal::SIGTERM).unwrap();
    let _ = wait_exit(&mut child);
}

/// Review r5 #4: the positive case. A prompt sent in the pod opens the gate; the session crush
/// writes for it afterwards is the pod's, and the freeze names it.
#[test]
fn crush_pod_freezes_into_the_session_of_its_prompt() {
    let s = Scratch::new();
    let proj = s.dir.join("proj");
    fs::create_dir_all(proj.join(".crush")).unwrap();
    let db = rusqlite::Connection::open(proj.join(".crush/crush.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, parent_session_id TEXT, title TEXT NOT NULL,
         message_count INTEGER NOT NULL DEFAULT 0, updated_at INTEGER NOT NULL, created_at INTEGER NOT NULL)",
    )
    .unwrap();
    let pty = Pty::new();
    let mut cmd = s.cmd(&["run", "crush"]);
    cmd.current_dir(&proj);
    let mut child = pty.spawn(cmd);
    pty.wait_for("READY");
    pty.master
        .try_clone()
        .unwrap()
        .write_all(b"fix the bug\r")
        .unwrap();
    s.wait_log("fix the bug");
    db.execute(
        "INSERT INTO sessions VALUES ('11111111-1111-4111-8111-111111111111', NULL, 'mine', 2,
         strftime('%s','now'), strftime('%s','now'))",
        [],
    )
    .unwrap();
    let id = pod_id(&s, &child);
    let out = cli(&s, &["freeze", &id, "--force"]);
    assert!(out.contains("frozen") && out.contains("(mine)"), "{out}");
    pty.wait_for("Press any key to thaw");
    let pod: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(s.dir.join("state/pods").join(format!("{id}.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(pod["sid"], "11111111-1111-4111-8111-111111111111", "{pod}");
    kill(Pid::from_raw(pid_of(&child)), Signal::SIGTERM).unwrap();
    assert_eq!(wait_exit(&mut child).code(), Some(143));
}

/// `cryopod pause` stops auto-freeze for every pod until `cryopod resume`.
#[test]
fn pause_stops_auto_freeze_until_resume() {
    let s = Scratch::new();
    assert!(cli(&s, &["pause"]).contains("paused"));
    assert!(cli(&s, &["status", "--json"]).contains("\"paused\": true"));
    let pty = Pty::new();
    let mut cmd = s.cmd(&["run", "claude"]);
    cmd.env("CRYOPOD_IDLE_MINUTES", "0.02")
        .env("CRYOPOD_TICK", "1s");
    let mut child = pty.spawn(cmd);
    pty.wait_for("READY");
    thread::sleep(Duration::from_secs(4));
    let froze_while_paused = pty.output().contains("Press any key to thaw");
    assert!(cli(&s, &["resume"]).contains("resumed"));
    if !froze_while_paused {
        pty.wait_for("Press any key to thaw");
    }
    kill(Pid::from_raw(pid_of(&child)), Signal::SIGTERM).unwrap();
    let _ = wait_exit(&mut child);
    assert!(!froze_while_paused, "auto-froze while paused");
}

/// A pinned pod neither auto-freezes nor freezes on a plain `freeze`; unpinned, it does.
#[test]
fn pin_keeps_a_pod_awake_until_unpin() {
    let s = Scratch::new();
    let pty = Pty::new();
    let mut cmd = s.cmd(&["run", "claude"]);
    cmd.env("CRYOPOD_IDLE_MINUTES", "0.1")
        .env("CRYOPOD_TICK", "1s");
    let mut child = pty.spawn(cmd);
    pty.wait_for("READY");
    let id = pod_id(&s, &child);
    assert!(cli(&s, &["pin", &id]).contains("pinned"));
    thread::sleep(Duration::from_secs(9));
    let froze = pty.output().contains("Press any key to thaw");
    let manual = cli(&s, &["freeze", &id, "--min-idle", "0s"]);
    let listed = cli(&s, &["list"]);
    assert!(cli(&s, &["unpin", &id]).contains("unpinned"));
    if !froze {
        pty.wait_for("Press any key to thaw");
    }
    kill(Pid::from_raw(pid_of(&child)), Signal::SIGTERM).unwrap();
    let _ = wait_exit(&mut child);
    assert!(!froze, "a pinned pod auto-froze");
    assert!(manual.contains("pinned by user"), "freeze: {manual}");
    assert!(listed.contains("pinned by user"), "list: {listed}");
}

/// `close` refuses an awake pod without --force, and ends a frozen one with its resume command.
#[test]
fn close_ends_a_frozen_pod() {
    let s = Scratch::new();
    let pty = Pty::new();
    let mut child = pty.spawn(s.cmd(&["run", "claude"]));
    pty.wait_for("READY");
    let id = pod_id(&s, &child);
    let out = cli(&s, &["close", &id]);
    assert!(out.contains("pod is awake"), "close awake: {out}");
    let out = cli(&s, &["freeze", &id, "--force"]);
    assert!(out.contains("frozen"), "freeze: {out}");
    pty.wait_for("Press any key to thaw");
    let out = cli(&s, &["close", &id]);
    assert!(out.contains("closed"), "close: {out}");
    let code = wait_exit(&mut child);
    assert_eq!(code.code(), Some(0));
    pty.wait_for("Closed by `cryopod close`");
    assert_eq!(starts(&s), 1, "close must not thaw the agent");
}

/// A forced freeze whose agent ignores the SIGTERM lapses 2 x the wait later. Keys typed
/// meanwhile are held; the lapse itself must release them, not the next key or tick.
#[test]
fn held_keys_flush_when_the_freeze_lapses() {
    let s = Scratch::new();
    let pty = Pty::new();
    let mut cmd = s.cmd(&["run", "claude"]);
    cmd.env("FAKE_TERM_DELAY", "60s")
        .env("CRYOPOD_TERM_WAIT", "1s");
    let mut child = pty.spawn(cmd);
    pty.wait_for("READY");
    let id = pod_id(&s, &child);
    let out = cli(&s, &["freeze", &id, "--force"]);
    assert!(out.contains("did not exit within 1 s"), "freeze: {out}");
    pty.master
        .try_clone()
        .unwrap()
        .write_all(b"held-keys\r")
        .unwrap();
    // the freeze lapses 2 s after the SIGTERM
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut got = false;
    while !got && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(100));
        got = input_after_start(&s, 1, "held-keys");
    }
    let agent = logged(&s.first_log_line(), "pid");
    let _ = kill(Pid::from_raw(agent), Signal::SIGKILL);
    let _ = wait_exit(&mut child);
    assert!(
        got,
        "the agent never got the held keys: {:?}",
        fs::read_to_string(s.log())
    );
}

/// After a thaw the pod queues keys until the new agent's output goes quiet (300 ms). A terminal
/// reply to the agent's startup query must not wait with them: qwen-code gives its Kitty probe
/// 200 ms (`kittyProtocolDetector.ts`), then types the late reply into its prompt.
#[test]
fn terminal_replies_reach_a_thawing_agent_at_once() {
    let s = Scratch::new();
    let pty = Pty::new();
    let mut child = pty.spawn(s.cmd(&["run", "claude"]));
    pty.wait_for("READY");
    let id = pod_id(&s, &child);
    let out = cli(&s, &["freeze", &id, "--force"]);
    assert!(out.contains("frozen"), "freeze: {out}");
    pty.wait_for("Press any key to thaw");
    let out = cli(&s, &["thaw", &id]);
    assert!(out.contains("thawed"), "thaw: {out}");
    // the second agent is raw once it prints READY; the terminal answers its query then
    let deadline = Instant::now() + WAIT;
    while pty.output().matches("READY").count() < 2 {
        assert!(Instant::now() < deadline, "no second READY");
        thread::sleep(Duration::from_millis(2));
    }
    let sent = Instant::now();
    pty.master
        .try_clone()
        .unwrap()
        .write_all(b"\x1b[I\x1b[?62;22c\x1b[?1u")
        .unwrap();
    while !input_after_start(&s, 2, "62;22c") {
        assert!(Instant::now() < deadline, "the reply never arrived");
        thread::sleep(Duration::from_millis(2));
    }
    let took = sent.elapsed();
    kill(Pid::from_raw(pid_of(&child)), Signal::SIGTERM).unwrap();
    let _ = wait_exit(&mut child);
    assert!(
        took < Duration::from_millis(150),
        "the reply reached the agent after {took:?}"
    );
}

/// A pod killed without cleanup leaves its file; once another program has its pid, `list` keeps
/// showing it. `forget` removes such a file, and never a live pod's.
#[test]
fn forget_removes_a_stale_pod_file_only() {
    let s = Scratch::new();
    // a live process that is not a pod, with a pod file left under its pid
    let mut other = Command::new("sleep")
        .arg("30")
        .spawn()
        .expect("spawn sleep");
    let pid = other.id().to_string();
    let pods = s.dir.join("state/pods");
    fs::create_dir_all(&pods).unwrap();
    let file = pods.join(format!("{pid}.json"));
    let sock = pods.join(format!("{pid}.sock"));
    fs::write(
        &file,
        format!(
            r#"{{"id":{pid},"agent":"claude","state":"frozen","socket":"{}"}}"#,
            sock.display()
        ),
    )
    .unwrap();
    assert!(
        cli(&s, &["list"]).contains(&pid),
        "the stale pod must show first"
    );
    // a live pod refuses
    let pty = Pty::new();
    let mut child = pty.spawn(s.cmd(&["run", "claude"]));
    pty.wait_for("READY");
    let id = pod_id(&s, &child);
    let out = cli(&s, &["forget", &id]);
    let live_kept = s.dir.join(format!("state/pods/{id}.json")).exists();
    let stale = cli(&s, &["forget", &pid]);
    let listed = cli(&s, &["list"]);
    let missing = s.cmd(&["forget", "999999999"]).output().unwrap();
    kill(Pid::from_raw(pid_of(&child)), Signal::SIGTERM).unwrap();
    let _ = wait_exit(&mut child);
    let _ = other.kill();
    let _ = other.wait();
    assert!(out.contains("still answers"), "forget live: {out}");
    assert!(live_kept, "a live pod's file was removed");
    assert!(stale.contains("forgotten"), "forget stale: {stale}");
    assert!(!file.exists(), "the stale file is still there");
    assert!(!listed.contains(&pid), "list still shows it: {listed}");
    assert_eq!(missing.status.code(), Some(1));
}

/// The fake agent's start lines in the log, parsed.
fn start_lines(s: &Scratch) -> Vec<serde_json::Value> {
    fs::read_to_string(s.log())
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| v.get("argv").is_some())
        .collect()
}

fn pod_file(s: &Scratch, id: &str) -> serde_json::Value {
    let path = s.dir.join("state/pods").join(format!("{id}.json"));
    serde_json::from_str(&fs::read_to_string(&path).expect("read the pod file"))
        .expect("parse the pod file")
}

/// Live test 2026-12-04: Gemini 0.72 deleted a chat (a cancelled prompt, no reply) as the
/// freeze stopped it; the thaw's `--resume` then failed ("No previous sessions found") and the
/// pod exited. Now the pod sees the chat is gone, says so, and a key starts a new chat.
#[test]
fn gemini_thaw_starts_a_new_chat_when_gemini_deleted_it() {
    let s = Scratch::new();
    let proj = s.dir.join("proj");
    fs::create_dir_all(&proj).unwrap();
    let gh = s.dir.join("gh");
    let chat = gh.join("tmp/p/chats/session-a.jsonl");
    let pty = Pty::new();
    let mut cmd = s.cmd(&["run", "gemini"]);
    cmd.current_dir(&proj)
        .env("CRYOPOD_GEMINI_HOME", &gh)
        .env("FAKE_RM_ON_TERM", &chat);
    let mut child = pty.spawn(cmd);
    pty.wait_for("READY");
    let id = pod_id(&s, &child);
    let cwd = pod_file(&s, &id)["cwd"].as_str().unwrap().to_owned();
    fs::create_dir_all(chat.parent().unwrap()).unwrap();
    fs::write(gh.join("tmp/p/.project_root"), &cwd).unwrap();
    let start = time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let head = serde_json::json!({"sessionId": "g-1", "startTime": start, "kind": "main"});
    fs::write(&chat, format!("{head}\n")).unwrap();
    let out = cli(&s, &["freeze", &id, "--force"]);
    assert!(out.contains("frozen"), "{out}");
    pty.wait_for("deleted this chat");
    let resume = pod_file(&s, &id)["resume"].to_string();
    assert!(
        !resume.contains("--resume"),
        "resume of a deleted chat: {resume}"
    );
    pty.master.try_clone().unwrap().write_all(b"x").unwrap();
    wait_starts(&s, 2);
    let argv = start_lines(&s)[1]["argv"].to_string();
    assert!(!argv.contains("--resume"), "thawed with {argv}");
    kill(Pid::from_raw(pid_of(&child)), Signal::SIGTERM).unwrap();
    assert_eq!(
        wait_exit(&mut child).code(),
        Some(143),
        "the pod kept running"
    );
}

/// Live test 2026-12-04: opencode 1.18 opens on an update dialog, which ate the thaw key. The
/// thaw sets `OPENCODE_DISABLE_AUTOUPDATE`; the first start leaves the user's env alone.
#[test]
fn opencode_thaw_turns_off_its_update_dialog() {
    let s = Scratch::new();
    let proj = s.dir.join("proj");
    fs::create_dir_all(&proj).unwrap();
    let sessions = s.dir.join("sessions.json");
    let pty = Pty::new();
    let mut cmd = s.cmd(&["run", "opencode"]);
    cmd.current_dir(&proj).env("FAKE_SESSIONS", &sessions);
    let mut child = pty.spawn(cmd);
    pty.wait_for("READY");
    let id = pod_id(&s, &child);
    let cwd = pod_file(&s, &id)["cwd"].as_str().unwrap().to_owned();
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let rows = serde_json::json!([{"id": "ses_1", "title": "mine", "directory": cwd,
        "created": ms, "updated": ms}]);
    fs::write(&sessions, rows.to_string()).unwrap();
    let out = cli(&s, &["freeze", &id, "--force"]);
    assert!(out.contains("frozen"), "{out}");
    pty.wait_for("Press any key to thaw");
    pty.master.try_clone().unwrap().write_all(b"x").unwrap();
    wait_starts(&s, 2);
    let lines = start_lines(&s);
    let env = |i: usize| lines[i]["env"].to_string();
    assert!(
        !env(0).contains("OPENCODE_DISABLE_AUTOUPDATE"),
        "first start: {}",
        env(0)
    );
    assert!(
        env(1).contains("\"OPENCODE_DISABLE_AUTOUPDATE=1\""),
        "thaw: {}",
        env(1)
    );
    assert!(
        lines[1]["argv"].to_string().contains("ses_1"),
        "{}",
        lines[1]
    );
    kill(Pid::from_raw(pid_of(&child)), Signal::SIGTERM).unwrap();
    assert_eq!(wait_exit(&mut child).code(), Some(143));
}

/// Review of 69d0be4 #6: keys typed while a freeze waits for a slow agent normally thaw the
/// pod at once. When the agent deleted its chat as it exited, they must not go into a new
/// chat the user did not ask for: the frozen screen stays and says what happened.
#[test]
fn keys_held_at_a_slow_freeze_do_not_open_a_new_chat_when_the_chat_was_deleted() {
    let s = Scratch::new();
    let proj = s.dir.join("proj");
    fs::create_dir_all(&proj).unwrap();
    let gh = s.dir.join("gh");
    let chat = gh.join("tmp/p/chats/session-a.jsonl");
    let pty = Pty::new();
    let mut cmd = s.cmd(&["run", "gemini"]);
    // exits 3 s after the SIGTERM: after the 2 s wait, before the freeze lapses at 4 s
    cmd.current_dir(&proj)
        .env("CRYOPOD_GEMINI_HOME", &gh)
        .env("FAKE_RM_ON_TERM", &chat)
        .env("FAKE_TERM_DELAY", "3s")
        .env("CRYOPOD_TERM_WAIT", "2s");
    let mut child = pty.spawn(cmd);
    pty.wait_for("READY");
    let id = pod_id(&s, &child);
    let cwd = pod_file(&s, &id)["cwd"].as_str().unwrap().to_owned();
    fs::create_dir_all(chat.parent().unwrap()).unwrap();
    fs::write(gh.join("tmp/p/.project_root"), &cwd).unwrap();
    let start = time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let head = serde_json::json!({"sessionId": "g-1", "startTime": start, "kind": "main"});
    fs::write(&chat, format!("{head}\n")).unwrap();
    let out = cli(&s, &["freeze", &id, "--force"]);
    assert!(out.contains("did not exit within 2 s"), "freeze: {out}");
    pty.master
        .try_clone()
        .unwrap()
        .write_all(b"yes go ahead\r")
        .unwrap();
    pty.wait_for("deleted this chat");
    thread::sleep(Duration::from_secs(1));
    assert_eq!(starts(&s), 1, "the held keys started a new chat");
    kill(Pid::from_raw(pid_of(&child)), Signal::SIGTERM).unwrap();
    assert_eq!(wait_exit(&mut child).code(), Some(143));
}

/// Review of 69d0be4 #5: when a thaw's resume fails at once (the agent's chat is gone, or the
/// agent changed), the pod used to end with the agent and the tab closed. Now the pod stays
/// frozen with the agent's message on screen, and a key tries again.
#[test]
fn a_resume_that_fails_at_once_keeps_the_pod() {
    let s = Scratch::new();
    let pty = Pty::new();
    let mut cmd = s.cmd(&["run", "claude"]);
    cmd.env("FAKE_FAIL_RESUME", "1");
    let mut child = pty.spawn(cmd);
    pty.wait_for("READY");
    let id = pod_id(&s, &child);
    let out = cli(&s, &["freeze", &id, "--force"]);
    assert!(out.contains("frozen"), "{out}");
    pty.wait_for("Press any key to thaw");
    let frozen = pod_file(&s, &id);
    pty.master.try_clone().unwrap().write_all(b"x").unwrap();
    wait_starts(&s, 2);
    pty.wait_for("exited right after the thaw");
    assert!(
        pty.output().contains("No previous sessions found"),
        "the agent's message is not on screen"
    );
    assert!(child.try_wait().unwrap().is_none(), "the pod ended");
    // review #1: the pod file is the frozen one again (an empty sid would block rivals)
    let again = pod_file(&s, &id);
    for k in ["state", "sid", "title", "mb", "frozen_at", "resume"] {
        assert_eq!(again[k], frozen[k], "{k} after the failed resume");
    }
    // review #2: a terminal reply (device attributes) is not a key: no new thaw
    thread::sleep(Duration::from_millis(400));
    pty.master
        .try_clone()
        .unwrap()
        .write_all(b"\x1b[?62;22c")
        .unwrap();
    thread::sleep(Duration::from_millis(800));
    assert_eq!(starts(&s), 2, "a terminal reply thawed the pod");
    pty.master.try_clone().unwrap().write_all(b"y").unwrap();
    wait_starts(&s, 3);
    let argv = start_lines(&s)[2]["argv"].to_string();
    assert!(
        argv.contains("--resume"),
        "the retry dropped the resume: {argv}"
    );
    kill(Pid::from_raw(pid_of(&child)), Signal::SIGTERM).unwrap();
    let _ = wait_exit(&mut child);
}

/// Review #4 of the safety net: keys typed while a fast freeze waits (the agent exits within
/// the wait, so the loop is busy) are read after the frozen screen is drawn. When the agent
/// deleted its chat, they must not open a new one.
#[test]
fn keys_typed_during_a_fast_freeze_do_not_open_a_new_chat_when_the_chat_was_deleted() {
    let s = Scratch::new();
    let proj = s.dir.join("proj");
    fs::create_dir_all(&proj).unwrap();
    let gh = s.dir.join("gh");
    let chat = gh.join("tmp/p/chats/session-a.jsonl");
    let pty = Pty::new();
    let mut cmd = s.cmd(&["run", "gemini"]);
    // exits 2 s after the SIGTERM, inside the 4 s wait
    cmd.current_dir(&proj)
        .env("CRYOPOD_GEMINI_HOME", &gh)
        .env("FAKE_RM_ON_TERM", &chat)
        .env("FAKE_TERM_DELAY", "2s")
        .env("CRYOPOD_TERM_WAIT", "4s");
    let mut child = pty.spawn(cmd);
    pty.wait_for("READY");
    let id = pod_id(&s, &child);
    let cwd = pod_file(&s, &id)["cwd"].as_str().unwrap().to_owned();
    fs::create_dir_all(chat.parent().unwrap()).unwrap();
    fs::write(gh.join("tmp/p/.project_root"), &cwd).unwrap();
    let start = time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let head = serde_json::json!({"sessionId": "g-1", "startTime": start, "kind": "main"});
    fs::write(&chat, format!("{head}\n")).unwrap();
    let out = thread::scope(|sc| {
        let freeze = sc.spawn(|| cli(&s, &["freeze", &id, "--force"]));
        thread::sleep(Duration::from_millis(1200)); // after the SIGTERM, before the exit
        pty.master
            .try_clone()
            .unwrap()
            .write_all(b"yes go ahead\r")
            .unwrap();
        freeze.join().unwrap()
    });
    assert!(out.contains("frozen"), "freeze: {out}");
    assert!(
        !fs::read_to_string(s.log())
            .unwrap()
            .contains("yes go ahead"),
        "the keys reached the agent before the SIGTERM: the test did not set up its case"
    );
    pty.wait_for("deleted this chat");
    thread::sleep(Duration::from_secs(1));
    assert_eq!(starts(&s), 1, "the typed keys started a new chat");
    kill(Pid::from_raw(pid_of(&child)), Signal::SIGTERM).unwrap();
    assert_eq!(wait_exit(&mut child).code(), Some(143));
}

/// Thawing a frozen pod must clear its stale pre-freeze `idle_since`, so `list` does not
/// immediately report the freshly thawed pod as `can freeze` before the next tick runs.
#[test]
fn thaw_clears_stale_idle_since_in_pod_file() {
    let s = Scratch::new();
    let pty = Pty::new();
    let mut cmd = s.cmd(&["run", "claude"]);
    // long tick so no background tick overwrites the thawed pod file before we inspect it
    cmd.env("CRYOPOD_TICK", "30s");
    let mut child = pty.spawn(cmd);
    pty.wait_for("READY");
    let id = pod_id(&s, &child);
    let out = cli(&s, &["freeze", &id, "--force"]);
    assert!(out.contains("frozen"), "freeze: {out}");
    pty.wait_for("Frozen at");
    let frozen_pod = pod_file(&s, &id);
    assert_ne!(
        frozen_pod["idle_since"].as_str(),
        Some("0001-01-01T00:00:00Z"),
        "frozen pod had idle_since from evaluation: {frozen_pod}"
    );
    let out = cli(&s, &["thaw", &id]);
    assert!(out.contains("thawed"), "thaw: {out}");
    let thawed_pod = pod_file(&s, &id);
    assert_eq!(
        thawed_pod["idle_since"].as_str(),
        Some("0001-01-01T00:00:00Z"),
        "thaw must clear stale idle_since: {thawed_pod}"
    );
    let listed = cli(&s, &["list"]);
    let row = listed.lines().nth(1).unwrap_or_default();
    assert!(
        row.contains("awake") && !row.contains("can freeze"),
        "freshly thawed pod must show awake, not can freeze: {listed}"
    );
    kill(Pid::from_raw(pid_of(&child)), Signal::SIGTERM).unwrap();
    assert_eq!(wait_exit(&mut child).code(), Some(143));
}
