//! The v0.4.0 adapters (hermes, kimi, grok, qwen, kilo), against sample stores in temp dirs.
//! No test runs a real agent: help text is preset and stores are written here.

use std::path::Path;
use std::time::{Duration, SystemTime};

use serde_json::json;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use super::super::grok::Grok;
use super::super::kimi::Kimi;
use super::super::opencode::OpenCode;
use super::super::qwen::Qwen;
use super::super::{Agent, FindError, Info, PodView};
use super::{now, pod, strings, write};
use crate::testutil::TempDir;

const UUID: &str = "123e4567-e89b-12d3-a456-426614174000";
const MIN: Duration = Duration::from_secs(60);

fn rfc3339(t: SystemTime) -> String {
    OffsetDateTime::from(t).format(&Rfc3339).unwrap()
}

/// The tests' "now" in seconds, as Python and JSON floats write it.
fn now_secs() -> f64 {
    now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

fn info(sid: &str) -> Info {
    Info {
        sid: sid.to_owned(),
        ..Info::default()
    }
}

/// A pod whose agent is pid `child` with `home` as the agent's home folder.
fn pod_of(home: &TempDir, child: i32) -> PodView {
    PodView {
        child,
        ..pod(Some(home.path()))
    }
}

fn ambiguous(r: &Result<Option<Info>, FindError>) -> bool {
    matches!(r, Err(FindError::Ambiguous(_)))
}

// ---- grok ----

const GROK_HELP: &str = "Grok Build TUI

Usage: grok [OPTIONS] [PROMPT] [COMMAND]

Arguments:
  [PROMPT]  Initial prompt for the interactive session

Options:
  -v, --version                         Print version
  -m, --model <MODEL>                   Model ID to use
  -p, --single <PROMPT>                 Single-turn prompt
      --prompt-file <PATH>              Single-turn prompt from a file
  -r, --resume [<SESSION_ID_OR_TITLE>]  Resume a session by ID or title
  -c, --continue                        Continue the most recent session
  -s, --session-id <SESSION_ID>         Use a specific session UUID
      --fork-session                    Create a new session ID when resuming

Commands:
  agent  Run the agent
  mcp    Manage MCP servers
";

fn grok() -> Grok {
    let mut g = Grok::new(Path::new(""), Path::new(""));
    g.0.set_help(GROK_HELP, "grok");
    g
}

fn grok_entries(home: &TempDir, entries: &serde_json::Value) {
    write(
        home.path().join("active_sessions.json"),
        &entries.to_string(),
    );
}

fn grok_summary(home: &TempDir, sid: &str, title: &str) {
    write(
        home.path().join(format!("sessions/%2Fw/{sid}/summary.json")),
        &json!({"session_summary": title, "created_at": rfc3339(now()), "updated_at": rfc3339(now() + MIN), "num_messages": 2})
            .to_string(),
    );
}

#[test]
fn grok_args() {
    let g = grok();
    for args in [&[][..], &["fix it"], &["-m", "x"], &["-r", UUID]] {
        assert!(g.interactive(&strings(args)), "{args:?}");
    }
    for args in [
        &["-p", "hi"][..],
        &["--single=hi"],
        &["--print", "hi"],
        &["--prompt-file", "x"],
        &["--prompt-json", "[]"],
        &["mcp", "list"],
        &["-v"],
    ] {
        assert!(!g.interactive(&strings(args)), "{args:?}");
    }
    for (args, want) in [
        (&["-r", UUID][..], Some(UUID)),
        (
            &["--resume=123e4567-e89b-12d3-a456-426614174000"],
            Some(UUID),
        ),
        (&["--load", UUID], Some(UUID)),
        (&["-s", UUID], Some(UUID)),
        (&["-r", "my title"], None),
        (&["-r"], None),
        (&["-c"], None),
    ] {
        assert_eq!(g.recorded_id(&strings(args)).as_deref(), want, "{args:?}");
    }
    for (args, want) in [
        (&["-r"][..], true),
        (&["--resume", "my title"], true),
        (&["-c"], true),
        (&["--continue"], true),
        (&["-r", UUID], false),
        (&["-s", UUID], false),
        (&[], false),
    ] {
        assert_eq!(g.resumes_unnamed(&strings(args)), want, "{args:?}");
    }
}

#[test]
fn grok_finds_the_session_by_pid() {
    let home = TempDir::new();
    let opened = rfc3339(now() + Duration::from_secs(1));
    grok_entries(
        &home,
        &json!([
            {"session_id": "s-other", "pid": 99, "cwd": "/w", "opened_at": opened},
            {"session_id": "s-1", "pid": 4242, "cwd": "/w", "opened_at": opened},
        ]),
    );
    grok_summary(&home, "s-1", "fix the bug");
    let got = grok().find(&pod_of(&home, 4242)).unwrap().unwrap();
    assert_eq!(
        (got.sid.as_str(), got.title.as_str()),
        ("s-1", "fix the bug")
    );
    assert!(
        !got.empty && !got.busy_known && got.active.is_some(),
        "{got:?}"
    );
    // the TUI may run under a wrapper: a pid in the child's tree counts too
    let mut p = pod_of(&home, 1);
    p.child_tree = vec![7, 4242];
    assert_eq!(grok().find(&p).unwrap().unwrap().sid, "s-1");
}

#[test]
fn grok_refuses_what_it_cannot_prove() {
    let home = TempDir::new();
    let g = grok();
    // no registry (or a community grok-cli that writes none): nothing
    assert!(g.find(&pod_of(&home, 4242)).unwrap().is_none());
    // an entry written before this pod started is a recycled pid's, not this pod's
    grok_entries(
        &home,
        &json!([{"session_id": "s-old", "pid": 4242, "cwd": "/w", "opened_at": rfc3339(now() - MIN)}]),
    );
    assert!(g.find(&pod_of(&home, 4242)).unwrap().is_none());
    // two sessions for this pod's process: refuse
    let opened = rfc3339(now() + Duration::from_secs(1));
    grok_entries(
        &home,
        &json!([
            {"session_id": "s-1", "pid": 4242, "cwd": "/w", "opened_at": opened},
            {"session_id": "s-2", "pid": 4242, "cwd": "/w", "opened_at": opened},
        ]),
    );
    assert!(ambiguous(&g.find(&pod_of(&home, 4242))));
    // a session with no summary yet has nothing to resume
    grok_entries(
        &home,
        &json!([{"session_id": "s-3", "pid": 4242, "cwd": "/w", "opened_at": opened}]),
    );
    let got = g.find(&pod_of(&home, 4242)).unwrap().unwrap();
    assert!(got.sid == "s-3" && got.empty, "{got:?}");
    // a broken registry is no registry
    write(home.path().join("active_sessions.json"), "{not json");
    assert!(g.find(&pod_of(&home, 4242)).unwrap().is_none());
}

#[test]
fn grok_resume_argv() {
    let g = grok();
    let args = strings(&[
        "--model",
        "x",
        "fix it",
        "-r",
        UUID,
        "--fork-session",
        "-s",
        UUID,
        "-p",
        "hi",
    ]);
    assert_eq!(
        g.resume_argv("grok", &args, &info("SID")),
        ["grok", "--model", "x", "--resume", "SID"]
    );
    let empty = Info {
        empty: true,
        ..info("SID")
    };
    assert_eq!(
        g.resume_argv("grok", &strings(&["-c", "-m", "x"]), &empty),
        ["grok", "-m", "x"]
    );
}

// ---- kilo ----

const KILO_HELP: &str = "kilo [project]

Commands:
  kilo run [message..]     run kilo with a message
  kilo session             manage sessions
  kilo [project]           start kilo tui                         [default]

Options:
  -m, --model         model to use in the format of provider/model    [string]
  -c, --continue      continue the last session                      [boolean]
  -s, --session       session id to continue                          [string]
      --fork          fork the session when continuing               [boolean]
      --cloud-fork    fetch session from cloud and continue locally  [boolean]
      --prompt        prompt to use                                   [string]
";

/// A fake `kilo` that prints `rows` only for the exact `session list` call cryopod makes
/// (in `session list`, `-s` means search, so it must not be passed).
fn fake_kilo(dir: &TempDir, rows: &serde_json::Value) -> std::path::PathBuf {
    let bin = dir.path().join("kilo");
    crate::testutil::write_exe(
        &bin,
        &format!(
            "#!/bin/sh\n[ \"$*\" = \"session list --format json -n 50\" ] || exit 3\ncat <<'X'\n{rows}\nX\n"
        ),
    );
    bin
}

fn kilo(bin: &Path) -> OpenCode {
    let mut k = OpenCode::kilo(bin, Path::new(""));
    k.0.set_help(KILO_HELP, "kilo");
    k
}

fn dir_pod(dir: &TempDir) -> PodView {
    PodView {
        cwd: dir.path().to_str().unwrap().to_owned(),
        ..pod(None)
    }
}

#[test]
fn kilo_args() {
    let k = kilo(Path::new(""));
    assert_eq!(k.name(), "kilo");
    assert!(k.interactive(&strings(&[])));
    assert!(k.interactive(&strings(&["myproj", "-m", "a/b"])));
    assert!(!k.interactive(&strings(&["run", "hi"])));
    assert!(!k.interactive(&strings(&["session", "list"])));
    assert_eq!(
        k.recorded_id(&strings(&["-s", "ses_1"])).as_deref(),
        Some("ses_1")
    );
    assert_eq!(
        k.recorded_id(&strings(&["--session=ses_2"])).as_deref(),
        Some("ses_2")
    );
    assert!(k.resumes_unnamed(&strings(&["-c"])) && !k.resumes_unnamed(&strings(&["-s", "x"])));
}

#[test]
fn kilo_uses_its_session_list_and_env_hook() {
    let _env = crate::testutil::env_lock();
    let ms = super::now_ms();
    let dir = TempDir::new();
    let d = dir.path().to_str().unwrap();
    let rows = json!([
        {"id": "ses_new", "title": "t", "created": ms + 500, "updated": ms + 900, "directory": d, "status": {"type": "busy"}},
        {"id": "ses_old", "title": "o", "created": ms - 999_999, "updated": ms, "directory": d},
    ]);
    let bin = fake_kilo(&dir, &rows);
    let got = kilo(&bin).find(&dir_pod(&dir)).unwrap().unwrap();
    assert_eq!((got.sid.as_str(), got.title.as_str()), ("ses_new", "t"));
    assert!(!got.busy_known, "status is in-memory only: {got:?}");
    // a recorded old session in the folder is still this pod's
    let p = PodView {
        recorded: Some("ses_old".into()),
        ..dir_pod(&dir)
    };
    assert!(
        ambiguous(&kilo(&bin).find(&p)),
        "ses_new is fresh and not ses_old"
    );
    // two fresh sessions: refuse
    let two = TempDir::new();
    let t = two.path().to_str().unwrap();
    let bin2 = fake_kilo(
        &two,
        &json!([{"id": "a", "created": ms + 1, "directory": t}, {"id": "b", "created": ms + 2, "directory": t}]),
    );
    assert!(ambiguous(&kilo(&bin2).find(&dir_pod(&two))));
    // CRYOPOD_KILO_BIN replaces a missing binary (and CRYOPOD_OPENCODE_BIN does not)
    let missing = kilo(&dir.path().join("missing"));
    std::env::set_var("CRYOPOD_OPENCODE_BIN", &bin);
    let via_opencode_var = missing.find(&dir_pod(&dir)).unwrap();
    std::env::remove_var("CRYOPOD_OPENCODE_BIN");
    std::env::set_var("CRYOPOD_KILO_BIN", &bin);
    let via_kilo_var = missing.find(&dir_pod(&dir)).unwrap();
    std::env::remove_var("CRYOPOD_KILO_BIN");
    assert!(via_opencode_var.is_none());
    assert_eq!(via_kilo_var.unwrap().sid, "ses_new");
}

#[test]
fn kilo_resume_argv() {
    let k = kilo(Path::new(""));
    let args = strings(&[
        "myproj",
        "--prompt",
        "hi",
        "-m",
        "a/b",
        "--cloud-fork",
        "--fork",
        "-c",
    ]);
    assert_eq!(
        k.resume_argv("kilo", &args, &info("SID")),
        ["kilo", "myproj", "-m", "a/b", "-s", "SID"]
    );
}

// ---- qwen ----

const QWEN_HELP: &str = "Usage: qwen [options] [command]

Qwen Code - Launch an interactive CLI, use -p/--prompt for non-interactive mode

Commands:
  qwen [query..]             Launch Qwen Code CLI                    [default]
  qwen mcp                   Manage MCP servers

Positionals:
  query  Positional prompt. Defaults to one-shot; use -i/--prompt-interactive for interactive.

Options:
  -m, --model                 Model                                   [string]
  -p, --prompt                Prompt. Appended to input on stdin.      [string]
  -i, --prompt-interactive    Execute the provided prompt and continue in
                              interactive mode                        [string]
  -c, --continue              Resume the most recent session.        [boolean]
  -r, --resume                Resume a specific session by its ID.    [string]
      --session-id            Specify a session ID for this run.      [string]
      --fork-session          Create a new forked session.           [boolean]
";

fn qwen() -> Qwen {
    let mut q = Qwen::new(Path::new(""), Path::new(""));
    q.0.set_help(QWEN_HELP, "qwen");
    q
}

/// `/w` as Qwen names its project folder: every non-alphanumeric character becomes `-`.
const QWEN_W: &str = "projects/-w/chats";

#[test]
fn qwen_args() {
    let q = qwen();
    for args in [&[][..], &["-m", "x"], &["-i", "hello"], &["-r", UUID]] {
        assert!(q.interactive(&strings(args)), "{args:?}");
    }
    for args in [
        &["-p", "hi"][..],
        &["--prompt=hi"],
        &["a question"],
        &["mcp", "list"],
    ] {
        assert!(!q.interactive(&strings(args)), "{args:?}");
    }
    for (args, want) in [
        (&["-r", UUID][..], Some(UUID)),
        (&["--resume", UUID], Some(UUID)),
        (&["--session-id", UUID], Some(UUID)),
        (&["--resume", "my title"], None),
        (&["--resume", UUID, "--fork-session"], None),
        (&["-c"], None),
    ] {
        assert_eq!(q.recorded_id(&strings(args)).as_deref(), want, "{args:?}");
    }
    for (args, want) in [
        (&["--resume"][..], true),
        (&["-r", "my title"], true),
        (&["-c"], true),
        (&["-r", UUID], false),
        (&["--session-id", UUID], false),
        (&[], false),
    ] {
        assert_eq!(q.resumes_unnamed(&strings(args)), want, "{args:?}");
    }
}

#[test]
fn qwen_finds_the_session_in_its_pid_registry() {
    let home = TempDir::new();
    let started = super::now_ms() + 1000;
    write(
        home.path().join("sessions/4242.json"),
        &json!({"schemaVersion": 1, "pid": 4242, "sessionId": "q-1", "cwd": "/w", "startedAt": started, "ipcToken": "secret"}).to_string(),
    );
    write(home.path().join(format!("{QWEN_W}/q-1.jsonl")), "{}\n");
    let got = qwen().find(&pod_of(&home, 4242)).unwrap().unwrap();
    assert_eq!(got.sid, "q-1");
    assert!(
        !got.empty && got.active.is_some() && !got.busy_known,
        "{got:?}"
    );
    // a record that names another pid, or predates the pod (a recycled pid), is not this pod's
    write(
        home.path().join("sessions/5.json"),
        &json!({"pid": 6, "sessionId": "q-x", "cwd": "/w", "startedAt": started}).to_string(),
    );
    write(
        home.path().join("sessions/7.json"),
        &json!({"pid": 7, "sessionId": "q-y", "cwd": "/w", "startedAt": super::now_ms() - 60_000})
            .to_string(),
    );
    assert!(qwen().find(&pod_of(&home, 5)).unwrap().is_none());
    assert!(qwen().find(&pod_of(&home, 7)).unwrap().is_none());
}

#[test]
fn qwen_falls_back_to_the_runtime_sidecar() {
    let home = TempDir::new();
    let started = now_secs() + 1.0;
    let side = |sid: &str, pid: i32| {
        write(
            home.path().join(format!("{QWEN_W}/{sid}.runtime.json")),
            &json!({"schema_version": 1, "pid": pid, "session_id": sid, "work_dir": "/w", "started_at": started}).to_string(),
        );
    };
    side("q-2", 4242);
    side("q-other", 99);
    let got = qwen().find(&pod_of(&home, 4242)).unwrap().unwrap();
    assert!(got.sid == "q-2" && got.empty, "no transcript yet: {got:?}");
    // two sidecars for this pod's process: refuse
    side("q-3", 4242);
    assert!(ambiguous(&qwen().find(&pod_of(&home, 4242))));
    // nothing for this pid: nothing
    assert!(qwen().find(&pod_of(&home, 1)).unwrap().is_none());
}

#[test]
fn qwen_resume_argv() {
    let q = qwen();
    let args = strings(&["-m", "x", "-i", "hello", "--session-id", UUID, "-c"]);
    assert_eq!(
        q.resume_argv("qwen", &args, &info("SID")),
        ["qwen", "-m", "x", "--resume", "SID"]
    );
    let empty = Info {
        empty: true,
        ..info("SID")
    };
    assert_eq!(
        q.resume_argv("qwen", &strings(&["-r", UUID, "-m", "x"]), &empty),
        ["qwen", "-m", "x"]
    );
}

// ---- kimi ----

const KIMI_HELP: &str = "Usage: kimi [options] [command]

The Starting Point for Next-Gen Agents

Options:
  -V, --version            output the version number
  -S, --session [id]       Resume a session. With ID: resume that session.
  -c, --continue           Continue the previous session for the working directory.
  -y, --yolo               Start in Ask When Needed mode
  -m, --model <model>      LLM model alias to use for this invocation.
  -p, --prompt <prompt>    Run one prompt non-interactively and print the response.
  --agent <name>           Agent profile to start the new session with.
  --agent-file <path>      Load an agent definition from a Markdown file.
  --environment <id>       Environment to bind the new session to.
  -h, --help               Show help.

Commands:
  export [options] <id>    Export a session
  session                  Manage sessions
  web [options]            Run the local Kimi server and open the web UI.
";

fn kimi() -> Kimi {
    let mut k = Kimi::new(Path::new(""), Path::new(""));
    k.0.set_help(KIMI_HELP, "kimi");
    k
}

/// A `state.json` under the folder Kimi names for `cwd` (`wd_<slug>_<hash>`; the hash is fake).
fn kimi_session(home: &TempDir, wd: &str, sid: &str, cwd: &str, created: i64, archived: bool) {
    write(
        home.path().join(format!("sessions/{wd}_0123456789ab/{sid}/state.json")),
        &json!({"id": sid, "version": 2, "cwd": cwd, "title": format!("title {sid}"), "createdAt": created, "updatedAt": created + 100, "archived": archived}).to_string(),
    );
}

fn kimi_lock(home: &TempDir, sid: &str, pid: i32, started: i64) {
    write(
        home.path().join(format!("locks/sessions/{sid}.lock")),
        &json!({"version": 1, "token": format!("{pid}:x"), "pid": pid, "hostname": "h", "startedAt": started, "clientIdentity": "kimi_code_cli"}).to_string(),
    );
}

#[test]
fn kimi_args() {
    let k = kimi();
    for args in [&[][..], &["-m", "k2"], &["-S", "session_1"], &["-c"]] {
        assert!(k.interactive(&strings(args)), "{args:?}");
    }
    for args in [
        &["-p", "hi"][..],
        &["--prompt=hi"],
        &["web"],
        &["export", "session_1"],
        &["-V"],
    ] {
        assert!(!k.interactive(&strings(args)), "{args:?}");
    }
    for (args, want) in [
        (&["-S", "session_1"][..], Some("session_1")),
        (&["--session=session_1"], Some("session_1")),
        (&["-r", "session_1"], Some("session_1")),
        (&["-S"], None),
        (&["-S", "-m", "x"], None),
    ] {
        assert_eq!(k.recorded_id(&strings(args)).as_deref(), want, "{args:?}");
    }
    for (args, want) in [
        (&["-S"][..], true),
        (&["--resume"], true),
        (&["-c"], true),
        (&["-C"], true),
        (&["-S", "session_1"], false),
        (&[], false),
    ] {
        assert_eq!(k.resumes_unnamed(&strings(args)), want, "{args:?}");
    }
}

#[test]
fn kimi_lock_held_by_the_pod_is_exact_and_busy() {
    let home = TempDir::new();
    let ms = super::now_ms();
    kimi_session(&home, "wd_w", "session_old", "/w", ms - 999_999, false);
    kimi_session(&home, "wd_w", "session_new", "/w", ms + 500, false);
    kimi_lock(&home, "session_old", 4242, ms + 800);
    // the lock beats the folder rule: the pod resumed session_old and is working in it
    let got = kimi().find(&pod_of(&home, 4242)).unwrap().unwrap();
    assert_eq!(
        (got.sid.as_str(), got.title.as_str()),
        ("session_old", "title session_old")
    );
    assert!(
        got.busy_known && got.busy && got.active.is_some(),
        "{got:?}"
    );
    // a lock taken before this pod started is a recycled pid's: back to the folder rule
    kimi_lock(&home, "session_old", 4242, ms - 60_000);
    let got = kimi().find(&pod_of(&home, 4242)).unwrap().unwrap();
    assert_eq!(got.sid, "session_new");
    // this pod's process holding two sessions: refuse
    kimi_lock(&home, "session_old", 4242, ms + 800);
    kimi_lock(&home, "session_new", 4242, ms + 800);
    assert!(ambiguous(&kimi().find(&pod_of(&home, 4242))));
}

#[test]
fn kimi_picks_the_session_born_after_start() {
    let home = TempDir::new();
    let ms = super::now_ms();
    kimi_session(&home, "wd_w", "session_old", "/w", ms - 999_999, false);
    kimi_session(&home, "wd_w", "session_gone", "/w", ms + 300, true);
    kimi_session(&home, "wd_x", "session_x", "/x", ms + 400, false);
    kimi_session(&home, "wd_w", "session_new", "/w", ms + 500, false);
    let got = kimi().find(&pod_of(&home, 4242)).unwrap().unwrap();
    assert_eq!(got.sid, "session_new");
    assert!(got.busy_known && !got.busy, "no lock held: idle {got:?}");
    // a lock on it held by another process: busy state unknown
    kimi_lock(&home, "session_new", 99, ms + 800);
    let got = kimi().find(&pod_of(&home, 4242)).unwrap().unwrap();
    assert!(got.sid == "session_new" && !got.busy_known, "{got:?}");
    // resumed by position, or a recorded id that is not the fresh one: refuse
    let mut p = pod_of(&home, 4242);
    p.unknown_resume = true;
    assert!(ambiguous(&kimi().find(&p)));
    let mut p = pod_of(&home, 4242);
    p.recorded = Some("session_old".into());
    assert!(ambiguous(&kimi().find(&p)));
    kimi_session(&home, "wd_w", "session_two", "/w", ms + 600, false);
    assert!(ambiguous(&kimi().find(&pod_of(&home, 4242))));
}

#[test]
fn kimi_reads_the_folder_kimi_names_for_the_cwd() {
    let home = TempDir::new();
    let ms = super::now_ms();
    // Kimi's slug: the folder's base name, lower case, runs of other characters as one `-`
    kimi_session(
        &home,
        "wd_my---proj",
        "session_a",
        "/a/My -$Proj!",
        ms + 500,
        false,
    );
    let p = PodView {
        cwd: "/a/My -$Proj!".into(),
        ..pod_of(&home, 4242)
    };
    assert_eq!(kimi().find(&p).unwrap().unwrap().sid, "session_a");
    assert!(
        kimi()
            .find(&pod_of(&TempDir::new(), 4242))
            .unwrap()
            .is_none(),
        "no store"
    );
}

#[test]
fn kimi_resume_argv() {
    let k = kimi();
    let args = strings(&[
        "-m",
        "k2",
        "--agent",
        "coder",
        "-S",
        "session_old",
        "--yolo",
    ]);
    assert_eq!(
        k.resume_argv("kimi", &args, &info("SID")),
        ["kimi", "-m", "k2", "--yolo", "-S", "SID"]
    );
    let args = strings(&["-c", "--environment", "e1", "-m", "x", "-C"]);
    assert_eq!(
        k.resume_argv("kimi", &args, &info("SID")),
        ["kimi", "-m", "x", "-S", "SID"]
    );
}
