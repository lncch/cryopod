//! Ported from `internal/adopt/adopt_test.go`. Every stand-in agent is a copy-free symlink to this
//! test binary named `claude`, started detached (its parent is init), so "already under a pod"
//! is decided by the stand-in's own ancestry and not by whatever runs `cargo test`. Each is
//! killed by process group and its group must be gone before the test ends (the leak guard).

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::{self, sleep};
use std::time::{Duration, Instant, SystemTime};

use nix::sys::signal::{killpg, Signal};
use nix::unistd::Pid;

use super::screen::prompt_empty;
use super::*;
use crate::testutil::{copy_exe, write_exe, TempDir};

const CLAUDE_HELP: &str = "Usage: claude [options] [command] [prompt]

Options:
  -r, --resume [value]                  Resume a conversation by session ID
  --append-system-prompt <prompt>       Append a system prompt
  --model <model>                       Model for the current session
  --skip <filter>                       A test harness flag standing in for a value flag
";

/// The arguments that make this test binary sleep when it runs as a stand-in (see
/// `helper_sleep`). They show up in the stand-in's argv, so `resume` output has them too.
const STAND: [&str; 3] = ["--exact", "adopt::tests::helper_sleep", "--test-threads=1"];
/// What the resume command keeps of `STAND`: the prompt-like test name is dropped.
const KEPT: &str = "--exact --test-threads=1";

/// Runs inside a stand-in agent: sleeps. A normal test run does nothing.
#[test]
fn helper_sleep() {
    if std::env::var("STUB_SLEEP").is_ok_and(|v| v == "1") {
        sleep(Duration::from_secs(300));
        std::process::exit(0);
    }
}

/// Runs inside a stand-in pod: starts the stand-in agent below it and waits.
#[test]
fn helper_pod() {
    if let Ok(link) = std::env::var("STUB_POD") {
        let _ = Command::new(link).args(STAND).status();
        std::process::exit(0);
    }
}

fn exe() -> PathBuf {
    fs::canonicalize(std::env::current_exe().expect("current exe")).expect("canonical exe")
}

/// A detached process group, killed on drop. The leak guard: the group must be gone after the
/// kill, or the test fails (a stand-in named claude of this test binary must never outlive it).
struct Detached(i32);

impl Drop for Detached {
    fn drop(&mut self) {
        let _ = killpg(Pid::from_raw(self.0), Signal::SIGKILL);
        let end = Instant::now() + Duration::from_secs(10);
        while killpg(Pid::from_raw(self.0), None).is_ok() {
            if Instant::now() > end {
                assert!(
                    thread::panicking(),
                    "LEAK: stand-in process group {} survived SIGKILL",
                    self.0
                );
                return;
            }
            sleep(Duration::from_millis(20));
        }
    }
}

/// Starts `prog args` with no parent of ours (an `sh` forks it and exits, so init adopts it).
/// Returns its group and pid once it has exec'd `prog`.
fn detach(prog: &str, args: &[&str], envs: &[(&str, &str)]) -> (Detached, i32) {
    let mut cmd = Command::new("sh");
    cmd.args([
        "-c",
        r#""$@" </dev/null >/dev/null 2>&1 & echo $!"#,
        "sh",
        prog,
    ])
    .args(args)
    .envs(envs.iter().copied())
    .env("STUB_SLEEP", "1")
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .process_group(0);
    let mut sh = cmd.spawn().expect("spawn sh");
    let group = Detached(i32::try_from(sh.id()).expect("pid fits"));
    let mut text = String::new();
    sh.stdout
        .take()
        .expect("piped stdout")
        .read_to_string(&mut text)
        .expect("read pid");
    sh.wait().expect("reap sh");
    let pid: i32 = text.trim().parse().expect("pid of the stand-in");
    wait_for(|| procs::argv(pid).is_ok_and(|a| a.first().map(String::as_str) == Some(prog)));
    (group, pid)
}

fn wait_for(mut ok: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !ok() {
        assert!(Instant::now() < end, "stand-in did not start");
        sleep(Duration::from_millis(20));
    }
}

fn skip(c: &Candidate) -> &str {
    c.skip.as_ref().map_or("", Skip::text)
}

fn by_pane(cs: Vec<Candidate>) -> HashMap<String, Candidate> {
    cs.into_iter().map(|c| (c.pane.clone(), c)).collect()
}

fn idle(sid: &str) -> Info {
    Info {
        sid: sid.into(),
        busy_known: true,
        active: Some(SystemTime::now() - Duration::from_mins(10)),
        ..Info::default()
    }
}

fn busy(sid: &str) -> Info {
    Info {
        sid: sid.into(),
        busy_known: true,
        busy: true,
        active: Some(SystemTime::now() - Duration::from_hours(1)),
        ..Info::default()
    }
}

fn info_for(m: HashMap<i32, Info>) -> FindInfo {
    Box::new(move |_, v| Ok(m.get(&v.child).cloned()))
}

/// Fake `herdr`, `tmux` and `claude` on a private `PATH`. Fixtures are files in `dir`;
/// commands received go to `dir/log`.
struct Env {
    /// First, so the stand-ins are gone before their folder is.
    stand_ins: Vec<Detached>,
    ad: Adopter,
    dir: TempDir,
}

impl Env {
    fn new() -> Env {
        let dir = TempDir::new();
        let state = dir.path().join("state");
        fs::create_dir_all(dir.path().join("standin")).expect("mkdir");
        symlink(exe(), dir.path().join("standin/claude")).expect("symlink");
        let env = Env {
            ad: Adopter {
                path: Some(OsString::from(format!(
                    "{}:/usr/bin:/bin",
                    dir.path().display()
                ))),
                state_dir: state,
                find_info: info_for(HashMap::new()),
                cryopod_cmd: Box::new(|| "/opt/cryopod".to_owned()),
                // the runner itself may sit under herdr and claude
                in_mux_or_agent: Box::new(|_, _| true),
                // stand-ins have no terminal; the foreground test sets its own answer
                is_foreground: Box::new(|_| Ok(true)),
                exit_wait: Duration::from_secs(20),
            },
            dir,
            stand_ins: Vec::new(),
        };
        let fix = format!("FIX={}\n", env.dir.path().display());
        env.script("claude", &format!("cat <<'X'\n{CLAUDE_HELP}X\n"));
        env.script(
            "herdr",
            &format!(
                r#"{fix}case "$1 $2" in
"agent list") cat "$FIX/agents.json" ;;
"pane process-info") cat "$FIX/pi_$4.json" ;;
"pane read") [ "$4 $5 $6 $7" = "--source visible --format ansi" ] || exit 2; cat "$FIX/screen_$3" ;;
*) echo "$@" >> "$FIX/log" ;;
esac
"#
            ),
        );
        env.script(
            "tmux",
            &format!(
                r#"{fix}case "$1" in
list-panes) cat "$FIX/tmux_panes" ;;
capture-pane) [ "$2 $3 $4" = "-e -p -t" ] || exit 2; cat "$FIX/screen_$5" ;;
*) echo "$@" >> "$FIX/log" ;;
esac
"#
            ),
        );
        env
    }

    fn script(&self, name: &str, body: &str) {
        let p = self.dir.path().join(name);
        write_exe(&p, &format!("#!/bin/sh\n{body}"));
    }

    fn file(&self, name: &str, body: &str) {
        fs::write(self.dir.path().join(name), body).expect("write fixture");
    }

    fn log(&self) -> String {
        fs::read_to_string(self.dir.path().join("log")).unwrap_or_default()
    }

    fn link(&self) -> String {
        self.dir.path().join("standin/claude").display().to_string()
    }

    /// A stand-in claude whose parent is init.
    fn agent(&mut self, extra: &[&str]) -> i32 {
        let args: Vec<&str> = STAND.iter().chain(extra).copied().collect();
        let (g, pid) = detach(&self.link(), &args, &[]);
        self.stand_ins.push(g);
        pid
    }

    /// A stand-in claude under a detached `sh` (a tmux pane's shell): returns `(sh, agent)`.
    fn agent_in_shell(&mut self, extra: &[&str]) -> (i32, i32) {
        let link = self.link();
        let mut args = vec!["-c", r#""$0" "$@"; true"#, &link];
        args.extend(STAND);
        args.extend(extra);
        let (g, root) = detach("/bin/sh", &args, &[]);
        self.stand_ins.push(g);
        let mut kid = 0;
        wait_for(|| {
            let t = procs::snapshot().expect("snapshot");
            kid = t.descendants(root).first().copied().unwrap_or(0);
            kid != 0 && procs::argv(kid).is_ok_and(|a| a.first() == Some(&link))
        });
        (root, kid)
    }

    /// A stand-in pod: a copy of this binary named `cryopod` with a stand-in claude below it.
    fn pod(&mut self) -> (i32, i32) {
        let copy = self.dir.path().join("cryopod");
        copy_exe(&exe(), &copy);
        let copy = copy.display().to_string();
        let link = self.link();
        let (g, pod) = detach(
            &copy,
            &["--exact", "adopt::tests::helper_pod", "--test-threads=1"],
            &[("STUB_POD", &link)],
        );
        self.stand_ins.push(g);
        let mut kid = 0;
        wait_for(|| {
            let t = procs::snapshot().expect("snapshot");
            kid = t.descendants(pod).first().copied().unwrap_or(0);
            kid != 0 && procs::argv(kid).is_ok_and(|a| a.first() == Some(&link))
        });
        (pod, kid)
    }

    /// herdr lists one idle claude per `(pane id, pid)`.
    fn herdr(&self, panes: &[(&str, i32)]) {
        let rows: Vec<String> = panes
            .iter()
            .map(|(id, _)| {
                format!(r#"{{"agent":"claude","pane_id":"{id}","agent_status":"idle"}}"#)
            })
            .collect();
        for (id, pid) in panes {
            self.file(
                &format!("pi_{id}.json"),
                &format!(
                    r#"{{"id":"x","result":{{"process_info":{{"foreground_processes":[{{"pid":{pid},"argv0":"claude","argv":["claude"],"cwd":"/w"}}]}}}}}}"#
                ),
            );
        }
        self.file(
            "agents.json",
            &format!(r#"{{"id":"x","result":{{"agents":[{}]}}}}"#, rows.join(",")),
        );
    }

    fn find(&self) -> Vec<Candidate> {
        self.ad.find(&mut Vec::new()).expect("find")
    }
}

const RULE: &str = "──────────────────────────────";

const HISTORY: &str =
    "❯ reply with only the word: pineapple\n\n⏺ pineapple\n\n✻ Crunched for 3s\n\n";

fn candidate(
    mux: Mux,
    pane: &str,
    pid: i32,
    agent: &str,
    skip: Option<Skip>,
    command: &str,
) -> Candidate {
    Candidate {
        mux,
        pane: pane.into(),
        pid,
        agent: agent.into(),
        argv: Vec::new(),
        cwd: String::new(),
        skip,
        command: command.into(),
    }
}

#[test]
fn herdr_candidates() {
    let mut e = Env::new();
    let (p1, p2, p3) = (e.agent(&[]), e.agent(&[]), e.agent(&[]));
    e.herdr(&[("w1:p1", p1), ("w1:p2", p2), ("w1:p3", p3)]);
    e.ad.find_info = info_for(HashMap::from([
        (p1, idle("S1")),
        (p2, busy("S2")),
        (p3, idle("S3")),
    ]));
    e.file("screen_w1:p1", "some output\n│ ❯ │\n");
    e.file("screen_w1:p2", "❯\n");
    e.file(
        "screen_w1:p3",
        &format!("{HISTORY}{RULE}\n❯ hello\n{RULE}\n"),
    );
    let m = by_pane(e.find());
    let c = &m["w1:p1"];
    assert!(
        c.skip.is_none()
            && c.command == "/opt/cryopod run claude --resume S1"
            && c.pid == p1
            && c.mux == Mux::Herdr,
        "p1: {c:?}"
    );
    assert_eq!(skip(&m["w1:p2"]), "the agent is busy");
    assert_eq!(skip(&m["w1:p3"]), "may have unsent text");
}

#[test]
fn skip_rules() {
    let mut e = Env::new();
    let (recent, no_sid, other) = (e.agent(&[]), e.agent(&[]), e.agent(&[]));
    e.herdr(&[("a", recent), ("b", no_sid), ("c", other)]);
    let mut fresh = idle("R");
    fresh.active = Some(SystemTime::now() - Duration::from_secs(30));
    e.ad.find_info = info_for(HashMap::from([(recent, fresh), (other, idle("O"))]));
    e.file("screen_c", "❯\n");
    let m = by_pane(e.find());
    let recent_skip = skip(&m["a"]);
    assert!(
        recent_skip.starts_with("used 30 s ago") || recent_skip.starts_with("used 3"),
        "recent: {recent_skip:?}"
    );
    assert_eq!(skip(&m["b"]), "session id unknown");
    assert_eq!(skip(&m["c"]), "", "ok");
    assert!(prompt_empty("x\n| ❯\n"), "bar prompt");
    assert!(!prompt_empty("no prompt here"), "no prompt");
    assert!(!prompt_empty("❯\n❯ hi"), "last prompt typed");
}

#[test]
fn prompt_real_captures() {
    let status = "\n  ? for shortcuts\n  Opus  ctx 12%\n";
    let cases = [
        (
            "empty box with history",
            format!("{HISTORY}{RULE}\n❯ \n{RULE}{status}"),
            true,
        ),
        (
            "draft in box",
            format!("{HISTORY}{RULE}\n❯ half typed\n{RULE}{status}"),
            false,
        ),
        (
            "permission dialog",
            format!("{HISTORY}Do you want to proceed?\n❯ 1. Yes\n  2. No\n"),
            false,
        ),
        (
            "permission dialog in box",
            format!("{HISTORY}{RULE}\nDo you want to proceed?\n❯ 1. Yes\n  2. No\n{RULE}{status}"),
            false,
        ),
        (
            "no border, history then empty",
            format!("{HISTORY}❯ \n"),
            true,
        ),
    ];
    for (name, screen, empty) in cases {
        assert_eq!(prompt_empty(&screen), empty, "{name}");
    }
}

#[test]
fn plain_terminal_tab() {
    let mut e = Env::new();
    let pid = e.agent(&["--skip", "opus"]);
    e.file("agents.json", r#"{"id":"x","result":{"agents":[]}}"#);
    e.file("tmux_panes", "");
    e.ad.find_info = info_for(HashMap::from([(pid, idle("P1"))]));
    e.ad.in_mux_or_agent = Box::new(|_, _| false); // the runner itself may sit under herdr and claude
    let all = e.find();
    let got = all
        .iter()
        .find(|c| c.pid == pid)
        .expect("the stand-in is listed");
    assert_eq!(got.mux, Mux::Terminal);
    assert_eq!(got.skip, Some(Skip::PlainTab));
    assert_eq!(
        got.command,
        format!("/opt/cryopod run claude {KEPT} --skip opus --resume P1")
    );
    let mut out = Vec::new();
    e.ad.report(
        std::slice::from_ref(got),
        Run::Apply,
        Verify::Strict,
        &mut out,
    );
    let out = String::from_utf8(out).expect("utf-8");
    assert!(
        out.contains("Plain terminal tabs") && out.contains(&got.command) && e.log().is_empty(),
        "out: {out} log {:?}",
        e.log()
    );
    assert!(e.ad.apply(got).is_err(), "Apply must refuse a plain tab");
}

#[test]
fn control_chars_skip() {
    let mut e = Env::new();
    let pid = e.agent(&[]);
    e.herdr(&[("w", pid)]);
    e.file(
        "pi_w.json",
        &format!(
            r#"{{"id":"x","result":{{"process_info":{{"foreground_processes":[{{"pid":{pid},"argv0":"claude","argv":["claude","--append-system-prompt","a\u001bb"],"cwd":"/w"}}]}}}}}}"#
        ),
    );
    e.ad.find_info = info_for(HashMap::from([(pid, idle("S"))]));
    e.file("screen_w", "❯\n");
    let m = by_pane(e.find());
    assert_eq!(skip(&m["w"]), "arguments contain control characters");
}

#[test]
fn default_command_is_absolute() {
    let got = abs_cryopod(Some(OsString::from("/usr/bin:/bin").as_os_str()));
    assert!(
        got.starts_with('/') || got.starts_with("'/"),
        "not absolute: {got}"
    );
}

#[test]
fn type_failure_shows_command() {
    let mut e = Env::new();
    let pid = e.agent(&[]);
    // Apply re-checks the session before it stops the agent
    e.ad.find_info = info_for(HashMap::from([(pid, idle("S"))]));
    e.file("screen_%3", "❯\n");
    // capture-pane must work for the recheck, so the tmux fake fails only send-keys
    let fix = e.dir.path().display();
    e.script(
        "tmux",
        &format!(
            "FIX={fix}\ncase \"$1\" in capture-pane) cat \"$FIX/screen_$5\" ;; *) exit 1 ;; esac\n"
        ),
    );
    let c = candidate(
        Mux::Tmux,
        "%3",
        pid,
        "claude",
        None,
        "/opt/cryopod run claude --resume S",
    );
    let mut out = Vec::new();
    let code = e.ad.report(&[c], Run::Apply, Verify::Strict, &mut out);
    let out = String::from_utf8(out).expect("utf-8");
    assert!(
        code == 1
            && out
                .contains("agent stopped; type this yourself: /opt/cryopod run claude --resume S"),
        "code {code} out {out}"
    );
}

#[test]
fn under_pod_ancestors() {
    let mut e = Env::new();
    let (pod, child) = e.pod();
    let free = e.agent(&[]);
    e.herdr(&[("in", child), ("pod", pod), ("free", free)]);
    e.ad.find_info = info_for(HashMap::from([(child, idle("A")), (free, idle("B"))]));
    e.file("screen_free", "❯\n");
    let m = by_pane(e.find());
    for p in ["in", "pod"] {
        assert_eq!(m[p].skip, Some(Skip::UnderPod), "{p}");
    }
    assert_eq!(skip(&m["free"]), "", "free");
}

#[test]
fn tmux_apply() {
    let mut e = Env::new();
    let (root, pid) = e.agent_in_shell(&["--skip", "two words"]);
    e.file("tmux_panes", &format!("%3 {root} /w\n"));
    e.file("screen_%3", "❯ \n");
    e.ad.find_info = info_for(HashMap::from([(pid, idle("S2"))]));
    let cs: Vec<Candidate> = e
        .find()
        .into_iter()
        .filter(|c| c.mux == Mux::Tmux)
        .collect();
    assert_eq!(cs.len(), 1, "{cs:?}");
    let c = &cs[0];
    let want = format!("/opt/cryopod run claude {KEPT} --skip 'two words' --resume S2");
    assert!(c.skip.is_none() && c.command == want, "{c:?}");
    e.ad.apply(c).expect("apply");
    assert!(!alive(pid), "agent still alive");
    assert_eq!(
        e.log(),
        format!("send-keys -t %3 -l  {want}\nsend-keys -t %3 Enter\n")
    );
}

/// In tmux, an agent that is not the pane's foreground program (backgrounded with `&`, or
/// stopped with Ctrl+Z) is skipped: the typed command would land in whatever runs in front.
#[test]
fn tmux_skips_an_agent_not_in_the_foreground() {
    let mut e = Env::new();
    let (root, pid) = e.agent_in_shell(&[]);
    e.file("tmux_panes", &format!("%3 {root} /w\n"));
    e.file("screen_%3", "❯ \n");
    e.ad.find_info = info_for(HashMap::from([(pid, idle("S2"))]));
    e.ad.is_foreground = Box::new(|_| Ok(false));
    let cs: Vec<Candidate> = e
        .find()
        .into_iter()
        .filter(|c| c.mux == Mux::Tmux)
        .collect();
    assert_eq!(cs.len(), 1, "{cs:?}");
    assert_eq!(
        skip(&cs[0]),
        "not the pane's foreground program (it may be in the background or stopped)"
    );
    assert!(e.ad.apply(&cs[0]).is_err());
    assert!(alive(pid), "a skipped agent got stopped");
    assert_eq!(e.log(), "", "a skipped pane got typed into");
}

#[test]
fn apply_fails_types_nothing() {
    let e = Env::new();
    // A pid that cannot be signalled makes Apply fail before it types (the 20 s no-exit path
    // is not tested).
    let c = candidate(Mux::Tmux, "%9", 1 << 22, "other", None, "x");
    assert!(e.ad.apply(&c).is_err());
    assert_eq!(e.log(), "");
}

#[test]
fn dry_run_changes_nothing() {
    let mut e = Env::new();
    let pid = e.agent(&[]);
    e.herdr(&[("w1:p1", pid)]);
    e.ad.find_info = info_for(HashMap::from([(pid, idle("S1"))]));
    e.file("screen_w1:p1", "❯\n");
    let cs = e.find();
    let mut out = Vec::new();
    assert_eq!(e.ad.report(&cs, Run::DryRun, Verify::Strict, &mut out), 0);
    let out = String::from_utf8(out).expect("utf-8");
    assert!(
        out.contains("would adopt: /opt/cryopod run claude --resume S1"),
        "out: {out}"
    );
    assert!(
        alive(pid) && e.log().is_empty(),
        "dry run changed something: log={:?}",
        e.log()
    );
}

#[test]
fn unverified_needs_flag() {
    let e = Env::new();
    let c = candidate(
        Mux::Tmux,
        "%1",
        1,
        "codex",
        Some(Skip::Unverified),
        "cryopod run codex",
    );
    let mut out = Vec::new();
    e.ad.report(
        std::slice::from_ref(&c),
        Run::DryRun,
        Verify::Strict,
        &mut out,
    );
    e.ad.report(&[c], Run::DryRun, Verify::IncludeUnverified, &mut out);
    let s = String::from_utf8(out).expect("utf-8");
    assert!(
        s.contains("skipped, cannot check for unsent text") && s.contains("would adopt"),
        "out: {s}"
    );
}

fn proc_row(pid: i32, uid: u32) -> procs::Proc {
    procs::Proc {
        pid,
        ppid: 1,
        uid,
        rss_kb: 0,
        elapsed: Duration::ZERO,
        comm: String::new(),
        args: String::new(),
    }
}

#[test]
fn unknown_exec_fails_closed() {
    let e = Env::new();
    let me = getuid().as_raw();
    let same = Table::from_procs([proc_row(1 << 22, me)]);
    assert!(
        under_pod(&same, 1 << 22).is_err(),
        "same user: unreadable exec is an error"
    );
    let pane = Pane {
        id: "p".into(),
        pid: 1 << 22,
        name: "claude".into(),
        argv: Vec::new(),
        cwd: String::new(),
    };
    let c = e.ad.evaluate(Mux::Terminal, &pane, &same, &HashSet::new());
    assert_eq!(skip(&c), "cannot tell if it is under a pod");
    // A root-owned ancestor (login) whose exec path cannot be read is not a pod.
    let other = Table::from_procs([proc_row(1 << 22, me + 1)]);
    assert!(
        matches!(under_pod(&other, 1 << 22), Ok(false)),
        "other user"
    );
}

#[test]
fn no_executable_skips() {
    let mut e = Env::new();
    e.ad.cryopod_cmd = Box::new(String::new);
    let pid = e.agent(&[]);
    e.herdr(&[("w", pid)]);
    e.ad.find_info = info_for(HashMap::from([(pid, idle("S"))]));
    e.file("screen_w", "❯\n");
    let m = by_pane(e.find());
    assert_eq!(skip(&m["w"]), "cannot find the cryopod executable");
}

/// Apply looks again right before the SIGTERM: an agent that turned busy since Find is left alone.
#[test]
fn apply_rechecks_before_stop() {
    let mut e = Env::new();
    let (root, pid) = e.agent_in_shell(&[]);
    e.file("tmux_panes", &format!("%3 {root} /w\n"));
    e.file("screen_%3", "❯ \n");
    e.ad.find_info = info_for(HashMap::from([(pid, idle("S"))]));
    let all = e.find();
    let c = all.iter().find(|c| c.pid == pid).expect("candidate");
    assert!(c.skip.is_none(), "{c:?}");
    e.ad.find_info = info_for(HashMap::from([(pid, busy("S"))]));
    let err = e.ad.apply(c).expect_err("busy agent");
    assert!(err.contains("busy"), "err = {err}");
    assert!(
        alive(pid) && e.log().is_empty(),
        "agent stopped or keys typed: log={:?}",
        e.log()
    );
    // a new session id since Find: the typed command would resume the wrong chat
    e.ad.find_info = info_for(HashMap::from([(pid, idle("S-new"))]));
    assert!(
        e.ad.apply(c).is_err() && alive(pid),
        "session change not caught"
    );
}

/// An ancestor missing from the process table has no known owner, so `under_pod` fails closed.
#[test]
fn under_pod_missing_entry_fails_closed() {
    assert!(under_pod(&Table::default(), 1 << 22).is_err());
}

/// A pod in a plain terminal tab is named like its agent; it must not be listed as a plain tab.
#[test]
fn plain_tabs_skip_pods() {
    let mut e = Env::new();
    let copy = e.dir.path().join("cryopod");
    copy_exe(&exe(), &copy);
    let (g, pid) = detach(&copy.display().to_string(), &STAND, &[]);
    e.stand_ins.push(g);
    let mut t0 = procs::snapshot().expect("snapshot");
    t0.set_comm(pid, "claude"); // macOS ps shows argv[0]; Linux shows the file name
    e.ad.in_mux_or_agent = Box::new(|_, _| false);
    for x in e.ad.plain_tabs(&t0, &HashSet::new(), &HashSet::new()) {
        assert_ne!(x.pid, pid, "pod listed as a plain tab: {x:?}");
    }
}

#[test]
fn prompt_faint_suggestion() {
    let cases = [
        (
            "real capture",
            "❯\u{a0}\x1b[0m\x1b[2mrelease 0.3.8\x1b[0m",
            true,
        ),
        ("normal text after nbsp", "❯\u{a0}half typed", false),
        (
            "faint then normal char",
            "❯\u{a0}\x1b[2msugg\x1b[0mx",
            false,
        ),
        ("nbsp alone", "❯\u{a0}", true),
        ("normal space", "❯ ", true),
        ("combined 0;2", "❯\u{a0}\x1b[0;2mhint\x1b[0m", true),
        ("2 with color", "❯ \x1b[2;38;5;244mhint\x1b[m", true),
        ("38;2 rgb is not faint", "❯ \x1b[38;2;1;2;3mtext", false),
        ("reset by 22 then text", "❯ \x1b[2mhint\x1b[22mtext", false),
        ("bare reset then text", "❯ \x1b[2m\x1b[mtext", false),
        ("permission dialog", "❯ 1. Yes", false),
        ("unknown escape after prompt", "❯ \x1b[2m\x1bXhint", false),
        ("other CSI ignored", "❯ \x1b[2m\x1b[?25lhint\x1b[0m", true),
        ("OSC ignored", "❯ \x1b[2m\x1b]0;title\x07hint", true),
    ];
    for (name, line, empty) in cases {
        let screen = format!("{HISTORY}{RULE}\n{line}\n{RULE}\n  ? for shortcuts\n");
        assert_eq!(prompt_empty(&screen), empty, "{name}");
        // tmux -e colours the border lines too; the box must still be found
        let coloured = format!("{HISTORY}\x1b[2m{RULE}\x1b[0m\n{line}\n\x1b[2m{RULE}\x1b[0m\n");
        assert_eq!(prompt_empty(&coloured), empty, "{name} (coloured borders)");
    }
}

#[test]
fn no_tmux_server_is_silent() {
    let e = Env::new();
    e.script(
        "tmux",
        "echo 'no server running on /tmp/tmux-501/default' >&2\nexit 1\n",
    );
    e.file("agents.json", r#"{"id":"x","result":{"agents":[]}}"#);
    let mut warn = Vec::new();
    e.ad.find(&mut warn).expect("find");
    assert!(
        warn.is_empty(),
        "stderr = {:?}",
        String::from_utf8_lossy(&warn)
    );
    // other tmux failures still report
    e.script("tmux", "echo 'boom' >&2\nexit 1\n");
    assert!(
        e.ad.tmux_panes(&Table::default()).is_err(),
        "other tmux failure must still be an error"
    );
    let mut warn = Vec::new();
    e.ad.find(&mut warn).expect("find");
    assert!(
        String::from_utf8_lossy(&warn).starts_with("cryopod: tmux: "),
        "{warn:?}"
    );
}

#[test]
fn cryopod_cmd_prefers_stable_path() {
    let real = exe();
    let dir = TempDir::new();
    let link = dir.path().join("cryopod");
    symlink(&real, &link).expect("symlink");
    let path = |d: &Path| OsString::from(format!("{}:/usr/bin:/bin", d.display()));
    let got = abs_cryopod(Some(&path(dir.path())));
    assert_eq!(got, shell_quote(&link.display().to_string()));
    // a different cryopod on PATH is not this executable: keep the resolved path
    let other = TempDir::new();
    let script = other.path().join("cryopod");
    fs::write(&script, "#!/bin/sh\n").expect("write");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod");
    let got = abs_cryopod(Some(&path(other.path())));
    assert_eq!(got, shell_quote(&real.display().to_string()));
}

#[test]
fn prompt_continuation_lines() {
    let cases = [
        ("typed continuation", "❯\u{a0}\nmore text\n", false),
        (
            "faint continuation",
            "❯\u{a0}\n\x1b[2mmore hint\x1b[0m\n",
            true,
        ),
        ("blank continuation", "❯ \n   \n", true),
        ("continuation with box edges", "❯ \n│ │\n", true),
        ("typed on second of three", "❯ \n\nlast\n", false),
        ("pipe typed after prompt", "❯ a|\n", false),
        ("pipe typed mid line", "❯ | a\n", false),
        ("box edge at end", "❯ │\n", true),
        ("faint then edge", "❯ \x1b[2mhint\x1b[0m │\n", true),
        ("edge then text", "❯ │ x\n", false),
    ];
    for (name, body, empty) in cases {
        let screen = format!("{HISTORY}{RULE}\n{body}{RULE}\n  ? for shortcuts\n");
        assert_eq!(prompt_empty(&screen), empty, "{name}");
    }
}

/// The leak guard's own check: a detached group is gone once its guard drops.
#[test]
fn leak_guard_reaps_stand_ins() {
    let mut e = Env::new();
    let pid = e.agent(&[]);
    assert!(alive(pid));
    e.stand_ins.clear();
    wait_for(|| !alive(pid));
}
