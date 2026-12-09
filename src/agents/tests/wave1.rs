//! The v0.4.0 adapters (hermes, kimi, grok, qwen, kilo), against sample stores in temp dirs.
//! No test runs a real agent: help text is preset and stores are written here.

use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use serde_json::json;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use super::super::grok::Grok;
use super::super::hermes::Hermes;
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
    // no summary yet: empty or not cannot be told, so no session (never a guessed "empty")
    grok_entries(
        &home,
        &json!([{"session_id": "s-3", "pid": 4242, "cwd": "/w", "opened_at": opened}]),
    );
    assert!(g.find(&pod_of(&home, 4242)).unwrap().is_none());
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
    // a bare `-r` (its value is optional) does not swallow the next flag
    assert_eq!(
        g.resume_argv("grok", &strings(&["-r", "-m", "x"]), &info("SID")),
        ["grok", "-m", "x", "--resume", "SID"]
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
#[cfg(unix)]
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

#[cfg(unix)]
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
#[cfg(unix)]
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
  -y, --yolo                  Automatically accept all actions.      [boolean]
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
    let _env = crate::testutil::env_lock(); // find reads QWEN_RUNTIME_DIR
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
    let _env = crate::testutil::env_lock(); // find reads QWEN_RUNTIME_DIR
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
    write(home.path().join(format!("{QWEN_W}/q-2.jsonl")), "{}\n");
    let got = qwen().find(&pod_of(&home, 4242)).unwrap().unwrap();
    assert!(got.sid == "q-2" && !got.empty, "{got:?}");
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

/// A `state.json` under the folder Kimi names for its cwd (`wd_<slug>_<hash>`; the hash is fake).
fn kimi_state(home: &TempDir, wd: &str, state: &serde_json::Value) {
    let sid = state["id"].as_str().unwrap();
    write(
        home.path()
            .join(format!("sessions/{wd}_0123456789ab/{sid}/state.json")),
        &state.to_string(),
    );
}

fn kimi_session(home: &TempDir, wd: &str, sid: &str, cwd: &str, created: i64) {
    kimi_state(
        home,
        wd,
        &json!({"id": sid, "version": 2, "cwd": cwd, "title": format!("title {sid}"), "createdAt": created, "updatedAt": created + 100, "archived": false}),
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
    kimi_session(&home, "wd_w", "session_old", "/w", ms - 999_999);
    kimi_session(&home, "wd_w", "session_new", "/w", ms + 500);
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
    kimi_session(&home, "wd_w", "session_old", "/w", ms - 999_999);
    kimi_state(
        &home,
        "wd_w",
        &json!({"id": "session_gone", "cwd": "/w", "createdAt": ms + 300, "archived": true}),
    );
    kimi_session(&home, "wd_x", "session_x", "/x", ms + 400);
    kimi_session(&home, "wd_w", "session_new", "/w", ms + 500);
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
    kimi_session(&home, "wd_w", "session_two", "/w", ms + 600);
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

// ---- hermes ----

fn hermes() -> Hermes {
    // the flag table is built in: no help text to preset, and no binary runs
    Hermes::new(Path::new(""), Path::new(""))
}

/// One `sessions` row: id, source, cwd, `started_at`, `ended_at`, `end_reason`, parent, message
/// count, `model_config`.
type HRow<'a> = (
    &'a str,
    &'a str,
    &'a str,
    f64,
    Option<f64>,
    Option<&'a str>,
    Option<&'a str>,
    i64,
    &'a str,
);

/// `<dir>/state.db` with the columns of Hermes' `sessions` table that cryopod reads.
fn hermes_db(dir: &Path, rows: &[HRow<'_>]) {
    fs::create_dir_all(dir).unwrap();
    let path = dir.join("state.db");
    let _ = fs::remove_file(&path);
    let con = rusqlite::Connection::open(path).unwrap();
    con.execute_batch(
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, source TEXT NOT NULL, cwd TEXT,
         started_at REAL NOT NULL, ended_at REAL, end_reason TEXT, parent_session_id TEXT,
         message_count INTEGER DEFAULT 0, model_config TEXT, title TEXT, last_activity_at REAL)",
    )
    .unwrap();
    for (id, source, cwd, started, ended, reason, parent, n, cfg) in rows {
        con.execute(
            "INSERT INTO sessions VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            rusqlite::params![
                id,
                source,
                cwd,
                started,
                ended,
                reason,
                parent,
                n,
                cfg,
                format!("title {id}"),
                started + 5.0
            ],
        )
        .unwrap();
    }
}

/// `<dir>/runtime/active_sessions.json` with (pid, session id, lease time) entries.
fn hermes_leases(dir: &Path, leases: &[(i32, &str, f64)]) {
    let entries: Vec<serde_json::Value> = leases
        .iter()
        .map(|(pid, sid, at)| json!({"lease_id": format!("l{pid}"), "pid": pid, "session_id": sid, "surface": "cli", "started_at": at, "metadata": {"live_session_id": sid}}))
        .collect();
    write(
        dir.join("runtime/active_sessions.json"),
        &json!({"entries": entries}).to_string(),
    );
}

#[test]
fn hermes_args() {
    let h = hermes();
    for args in [
        &[][..],
        &["chat"],
        &["chat", "-q", "hello"],
        &["-m", "x", "chat"],
        &["-p", "coder"],
        &["chat", "-v"],
        &["--tui", "-r", "abc"],
    ] {
        assert!(h.interactive(&strings(args)), "{args:?}");
    }
    for args in [
        &["-z", "hi"][..],
        &["--oneshot=hi"],
        &["chat", "-Q", "-q", "x"],
        &["chat", "--query-file", "f"],
        &["chat", "-q", "x", "--oneshot"],
        &["sessions", "list"],
        &["-p", "coder", "gateway", "stop"],
        &["-V"],
        &["--help"],
    ] {
        assert!(!h.interactive(&strings(args)), "{args:?}");
    }
    for (args, want) in [
        (
            &["-r", "20261201_120000_ab12cd"][..],
            Some("20261201_120000_ab12cd"),
        ),
        (&["--resume=abc"], Some("abc")),
        (&["chat", "--resume", "abc"], Some("abc")),
        (&["-r", "latest"], None),
        (&["-r", "@work"], None),
        (&["-c"], None),
    ] {
        assert_eq!(h.recorded_id(&strings(args)).as_deref(), want, "{args:?}");
    }
    for (args, want) in [
        (&["-r", "latest"][..], true),
        (&["--resume", "@work"], true),
        (&["-c"], true),
        (&["-c", "my chat"], true),
        (&["chat", "--continue"], true),
        (&["-r", "abc"], false),
        (&[], false),
    ] {
        assert_eq!(h.resumes_unnamed(&strings(args)), want, "{args:?}");
    }
}

#[test]
fn hermes_lease_names_the_session() {
    let home = TempDir::new();
    let (t, old) = (now_secs(), now_secs() - 9999.0);
    hermes_leases(
        home.path(),
        &[(99, "s-other", t + 1.0), (4242, "s-1", t + 1.0)],
    );
    hermes_db(
        home.path(),
        &[
            // resumed: born long before the pod, and still beats a fresh row in the folder
            ("s-1", "cli", "/w", old, None, None, None, 3, ""),
            ("s-fresh", "cli", "/w", t + 2.0, None, None, None, 1, ""),
        ],
    );
    let got = hermes().find(&pod_of(&home, 4242)).unwrap().unwrap();
    assert_eq!((got.sid.as_str(), got.title.as_str()), ("s-1", "title s-1"));
    assert!(
        !got.empty && !got.busy_known && got.active.is_some(),
        "{got:?}"
    );
    // under a wrapper, and in a named profile's home (hermes -p coder)
    let prof = home.path().join("profiles/coder");
    hermes_leases(home.path(), &[]);
    hermes_leases(&prof, &[(77, "p-1", t + 1.0)]);
    hermes_db(
        &prof,
        &[("p-1", "cli", "/w", t + 1.0, None, None, None, 0, "")],
    );
    let mut p = pod_of(&home, 1);
    p.child_tree = vec![77];
    let got = hermes().find(&p).unwrap().unwrap();
    assert!(got.sid == "p-1" && got.empty, "no message yet: {got:?}");
    // the process claiming two sessions: refuse
    hermes_leases(
        home.path(),
        &[(4242, "s-1", t + 1.0), (4242, "s-fresh", t + 1.0)],
    );
    assert!(ambiguous(&hermes().find(&pod_of(&home, 4242))));
}

#[test]
fn hermes_follows_compression_and_refuses_a_chat_that_moved_on() {
    let home = TempDir::new();
    let t = now_secs();
    hermes_leases(home.path(), &[(4242, "s-1", t + 1.0)]);
    let delegate = r#"{"_delegate_from": "s-1"}"#;
    let db = |end: &str, kids: &[HRow<'_>]| {
        let mut rows = vec![(
            "s-1",
            "cli",
            "/w",
            t + 1.0,
            Some(t + 50.0),
            Some(end),
            None,
            9,
            "",
        )];
        rows.extend_from_slice(kids);
        hermes_db(home.path(), &rows);
    };
    let child = ("s-2", "cli", "/w", t + 50.0, None, None, Some("s-1"), 2, "");
    let worker = (
        "s-d",
        "cli",
        "/w",
        t + 20.0,
        None,
        None,
        Some("s-1"),
        4,
        delegate,
    );
    // compression moves the chat to a child row: the live tip is the pod's session
    db("compression", &[child, worker]);
    assert_eq!(
        hermes().find(&pod_of(&home, 4242)).unwrap().unwrap().sid,
        "s-2"
    );
    // two continuations of one compression: refuse
    db(
        "compression",
        &[
            child,
            ("s-3", "cli", "/w", t + 51.0, None, None, Some("s-1"), 1, ""),
        ],
    );
    assert!(ambiguous(&hermes().find(&pod_of(&home, 4242))));
    // /new, /resume or /branch ended the leased session: the lease is stale, refuse
    for reason in ["new_session", "resumed_other", "branched"] {
        db(reason, &[child]);
        assert!(ambiguous(&hermes().find(&pod_of(&home, 4242))), "{reason}");
    }
}

#[test]
fn hermes_without_a_usable_lease_takes_the_folder_rule() {
    let home = TempDir::new();
    let t = now_secs();
    let rows = [
        ("g-1", "cli", "/w", t + 1.0, None, None, None, 2, ""),
        ("g-old", "cli", "/w", t - 9999.0, None, None, None, 2, ""),
        ("g-once", "oneshot", "/w", t + 2.0, None, None, None, 2, ""),
        ("g-x", "cli", "/x", t + 2.0, None, None, None, 2, ""),
    ];
    hermes_db(home.path(), &rows);
    // no lease, a lease from a recycled pid, or one naming an id with no row (the gateway gave
    // the chat another id): the one fresh chat session in the folder
    for leases in [
        vec![],
        vec![(4242, "g-old", t - 60.0)],
        vec![(4242, "minted", t + 1.0)],
    ] {
        hermes_leases(home.path(), &leases);
        assert_eq!(
            hermes().find(&pod_of(&home, 4242)).unwrap().unwrap().sid,
            "g-1",
            "{leases:?}"
        );
    }
    // a pod that resumed by position, or runs in a profile it has no lease in: refuse / nothing
    let mut p = pod_of(&home, 4242);
    p.unknown_resume = true;
    assert!(ambiguous(&hermes().find(&p)));
    hermes_leases(home.path(), &[]);
    let p = PodView {
        args: strings(&["-p", "coder"]),
        ..pod_of(&home, 4242)
    };
    assert!(hermes().find(&p).unwrap().is_none());
    write(home.path().join("active_profile"), "coder\n");
    assert!(
        hermes().find(&pod_of(&home, 4242)).unwrap().is_none(),
        "sticky profile"
    );
    write(home.path().join("active_profile"), "default\n");
    // two fresh chats in the folder: refuse
    let mut two = rows.to_vec();
    two.push(("g-2", "local", "/w", t + 3.0, None, None, None, 0, ""));
    hermes_db(home.path(), &two);
    assert!(ambiguous(&hermes().find(&pod_of(&home, 4242))));
    // no store at all: nothing
    assert!(hermes()
        .find(&pod_of(&TempDir::new(), 4242))
        .unwrap()
        .is_none());
}

#[test]
fn hermes_resume_argv() {
    let h = hermes();
    let args = strings(&[
        "chat", "-m", "x", "-q", "hi", "--resume", "old", "-w", "--in", "d", "--yolo",
    ]);
    assert_eq!(
        h.resume_argv("hermes", &args, &info("SID")),
        ["hermes", "chat", "-m", "x", "--yolo", "--resume", "SID"]
    );
    let args = strings(&["-c", "my chat", "-p", "coder", "-z", "x"]);
    assert_eq!(
        h.resume_argv("hermes", &args, &info("SID")),
        ["hermes", "-p", "coder", "--resume", "SID"]
    );
    let empty = Info {
        empty: true,
        ..info("SID")
    };
    assert_eq!(
        h.resume_argv("hermes", &strings(&["-r", "old", "-m", "x"]), &empty),
        ["hermes", "-m", "x"]
    );
}

// ---- review round: one test per finding of the outside review (Gemini 4 Neon, 2026-12-01) ----

fn names_none(a: &dyn Agent, args: &[&str]) -> bool {
    a.recorded_id(&strings(args)).is_none()
}

/// #1: a compressed continuation of a session born before this pod is another chat's, not a
/// fresh one; a pod recorded on the parent follows the chain to it.
#[test]
fn review_01_hermes_compression_child_is_never_a_fresh_root() {
    let home = TempDir::new();
    let t = now_secs();
    hermes_db(
        home.path(),
        &[
            (
                "s-1",
                "cli",
                "/w",
                t - 100.0,
                Some(t + 5.0),
                Some("compression"),
                None,
                9,
                "",
            ),
            ("s-2", "cli", "/w", t + 5.0, None, None, Some("s-1"), 2, ""),
        ],
    );
    let mut pod2 = pod_of(&home, 4242);
    pod2.rivals = vec![super::super::Rival {
        id: 1,
        started: now() - 2 * MIN,
        sid: "s-1".into(),
        frozen: false,
    }];
    assert!(
        hermes().find(&pod2).unwrap().is_none(),
        "pod 2 took pod 1's continuation"
    );
    let pod1 = PodView {
        recorded: Some("s-1".into()),
        ..pod_of(&home, 1)
    };
    assert_eq!(hermes().find(&pod1).unwrap().unwrap().sid, "s-2");
}

/// #2: the pod's home is `QWEN_HOME`; `QWEN_RUNTIME_DIR` (inherited by the agent) holds the
/// transcripts.
#[test]
fn review_02_qwen_reads_qwen_runtime_dir_inside_a_pod() {
    let _env = crate::testutil::env_lock();
    let (home, rt) = (TempDir::new(), TempDir::new());
    write(
        home.path().join("sessions/4242.json"),
        &json!({"pid": 4242, "sessionId": "q-1", "cwd": "/w", "startedAt": super::now_ms() + 1000})
            .to_string(),
    );
    write(rt.path().join(format!("{QWEN_W}/q-1.jsonl")), "{}\n");
    std::env::set_var("QWEN_RUNTIME_DIR", rt.path());
    let got = qwen().find(&pod_of(&home, 4242));
    std::env::remove_var("QWEN_RUNTIME_DIR");
    let got = got.unwrap().unwrap();
    assert!(got.sid == "q-1" && !got.empty, "{got:?}");
}

/// #3: --fork / --cloud-fork / --fork-session start a new session: no recorded id, and not an
/// unnamed resume, so the born-after-start rule finds the fork.
#[test]
#[cfg(unix)]
fn review_03_fork_flags_record_no_session() {
    let _env = crate::testutil::env_lock();
    let k = kilo(Path::new(""));
    let o = OpenCode::new(Path::new(""), Path::new(""));
    for args in [
        &["-s", "ses_orig", "--fork"][..],
        &["-s", "ses_orig", "--cloud-fork"],
        &["-c", "--fork"],
    ] {
        assert!(
            names_none(&k, args) && !k.resumes_unnamed(&strings(args)),
            "kilo {args:?}"
        );
    }
    let args = &["-s", "ses_orig", "--fork"][..];
    assert!(
        names_none(&o, args) && !o.resumes_unnamed(&strings(args)),
        "opencode"
    );
    let args = &["-r", UUID, "--fork-session"][..];
    assert!(
        names_none(&grok(), args) && !grok().resumes_unnamed(&strings(args)),
        "grok"
    );
    assert!(
        names_none(&qwen(), args) && !qwen().resumes_unnamed(&strings(args)),
        "qwen"
    );
    // the fork, born after the pod started, is the pod's session
    let ms = super::now_ms();
    let dir = TempDir::new();
    let d = dir.path().to_str().unwrap();
    let bin = fake_kilo(
        &dir,
        &json!([{"id": "ses_orig", "created": ms - 999_999, "directory": d}, {"id": "ses_fork", "created": ms + 500, "directory": d}]),
    );
    let args = strings(&["-s", "ses_orig", "--fork"]);
    let p = PodView {
        recorded: kilo(&bin).recorded_id(&args),
        args,
        ..dir_pod(&dir)
    };
    assert_eq!(kilo(&bin).find(&p).unwrap().unwrap().sid, "ses_fork");
}

/// #4: a resume flag given twice with different values (or once without a value) names no
/// session; the same value twice still does.
#[test]
fn review_04_a_resume_flag_given_twice_is_unnamed() {
    let k = kilo(Path::new(""));
    let cases: [(&dyn Agent, &[&str]); 6] = [
        (&kimi(), &["-S", "session_1", "-S", "session_2"]),
        (&kimi(), &["-S", "session_1", "-S"]),
        (&hermes(), &["-r", "s1", "-r", "s2"]),
        (&hermes(), &["-r", "s1", "-r", "latest"]),
        (&k, &["-s", "ses_1", "-s", "ses_2"]),
        (
            &grok(),
            &[
                "-r",
                UUID,
                "--resume",
                "123e4567-e89b-12d3-a456-426614174999",
            ],
        ),
    ];
    for (a, args) in cases {
        assert!(
            names_none(a, args) && a.resumes_unnamed(&strings(args)),
            "{} {args:?}",
            a.name()
        );
    }
    assert_eq!(
        kimi()
            .recorded_id(&strings(&["-S", "a", "--session=a"]))
            .as_deref(),
        Some("a")
    );
}

/// #5: yargs reads `--continue=true` as -c; an empty session value is unnamed, never the next flag.
#[test]
fn review_05_opencode_flags_read_like_yargs() {
    let k = kilo(Path::new(""));
    assert!(k.resumes_unnamed(&strings(&["--continue=true"])));
    for args in [&["--session=", "-m", "a/b"][..], &["-s", "-m", "a/b"]] {
        assert!(
            names_none(&k, args) && k.resumes_unnamed(&strings(args)),
            "{args:?}"
        );
    }
}

/// #6: the transcript may sit under another project folder (another cwd spelling); none at all
/// means refuse, never "empty".
#[test]
fn review_06_qwen_finds_the_transcript_in_any_project_and_never_guesses_empty() {
    let _env = crate::testutil::env_lock(); // find reads QWEN_RUNTIME_DIR
    let home = TempDir::new();
    write(
        home.path().join("sessions/4242.json"),
        &json!({"pid": 4242, "sessionId": "q-1", "cwd": "/tmp/x", "startedAt": super::now_ms() + 1000}).to_string(),
    );
    let log = home.path().join("projects/-private-tmp-x/chats/q-1.jsonl");
    write(&log, "{}\n");
    let got = qwen().find(&pod_of(&home, 4242)).unwrap().unwrap();
    assert!(got.sid == "q-1" && !got.empty, "{got:?}");
    fs::remove_file(&log).unwrap();
    assert!(qwen().find(&pod_of(&home, 4242)).unwrap().is_none());
}

/// #7: yargs puts `[string]` on the wrapped line: `-i` takes a value, so `-i mcp` is not the
/// `mcp` subcommand.
#[test]
fn review_07_qwen_wrapped_string_flag_takes_a_value() {
    assert!(qwen().interactive(&strings(&["-i", "mcp"])));
}

/// #8: attached values and bundled short flags that involve a resume, session, profile or
/// continue letter name no session, and a resume never keeps them.
#[test]
fn review_08_attached_and_bundled_short_flags_refuse() {
    let uuid_r = format!("-r{UUID}");
    let uuid_s = format!("-s{UUID}");
    let cases: [(&dyn Agent, &[&str]); 6] = [
        (&kimi(), &["-yc"]),
        (&kimi(), &["-Ssession_1"]),
        (&hermes(), &["-vc"]),
        (&hermes(), &["-rlatest"]),
        (&grok(), &[uuid_r.as_str()]),
        (&grok(), &[uuid_s.as_str()]),
    ];
    for (a, args) in cases {
        assert!(
            names_none(a, args) && a.resumes_unnamed(&strings(args)),
            "{} {args:?}",
            a.name()
        );
    }
    let sid = info("SID");
    assert_eq!(
        kimi().resume_argv("kimi", &strings(&["-yc", "-m", "k2"]), &sid),
        ["kimi", "-m", "k2", "-S", "SID"]
    );
    assert_eq!(
        kimi().resume_argv("kimi", &strings(&["-Ssession_1"]), &sid),
        ["kimi", "-S", "SID"]
    );
    assert_eq!(
        hermes().resume_argv("hermes", &strings(&["-qhi", "-m", "x"]), &sid),
        ["hermes", "-m", "x", "--resume", "SID"]
    );
    assert_eq!(
        hermes().resume_argv("hermes", &strings(&["-rlatest"]), &sid),
        ["hermes", "--resume", "SID"]
    );
    assert_eq!(
        grok().resume_argv("grok", &strings(&[&uuid_r, "-m", "x"]), &sid),
        ["grok", "-m", "x", "--resume", "SID"]
    );
    // `hermes -pcoder` runs in the coder profile: without a lease there, no session
    let home = TempDir::new();
    hermes_db(
        home.path(),
        &[(
            "g-1",
            "cli",
            "/w",
            now_secs() + 1.0,
            None,
            None,
            None,
            2,
            "",
        )],
    );
    let p = PodView {
        args: strings(&["-pcoder"]),
        ..pod_of(&home, 4242)
    };
    assert!(hermes().find(&p).unwrap().is_none());
}

/// #9: a bare `--resume` (Qwen's picker) does not swallow the next flag.
#[test]
fn review_09_qwen_bare_resume_keeps_the_next_flag() {
    let sid = info("SID");
    assert_eq!(
        qwen().resume_argv("qwen", &strings(&["--resume", "-m", "qwen3-coder"]), &sid),
        ["qwen", "-m", "qwen3-coder", "--resume", "SID"]
    );
    assert_eq!(
        qwen().resume_argv("qwen", &strings(&["-r", "--yolo"]), &sid),
        ["qwen", "--yolo", "--resume", "SID"]
    );
}

/// #10: a summary that cannot be read or parsed refuses; only `num_messages: 0` is empty.
#[test]
fn review_10_grok_never_guesses_empty() {
    let home = TempDir::new();
    let opened = rfc3339(now() + Duration::from_secs(1));
    grok_entries(
        &home,
        &json!([{"session_id": "s-1", "pid": 4242, "cwd": "/w", "opened_at": opened}]),
    );
    let summary = home.path().join("sessions/%2Fw/s-1/summary.json");
    write(&summary, "{half written");
    assert!(
        grok().find(&pod_of(&home, 4242)).unwrap().is_none(),
        "unparseable"
    );
    write(
        &summary,
        &json!({"session_summary": "", "updated_at": opened, "num_messages": 0}).to_string(),
    );
    assert!(
        grok().find(&pod_of(&home, 4242)).unwrap().unwrap().empty,
        "no messages"
    );
}

/// #11: `hermes -c NAME` is an interactive chat (resumed by name: unnamed).
#[test]
fn review_11_hermes_continue_by_name_is_interactive() {
    for args in [
        &["-c", "my chat"][..],
        &["--continue", "work"],
        &["chat", "-c", "work"],
    ] {
        assert!(hermes().interactive(&strings(args)), "{args:?}");
        assert!(hermes().resumes_unnamed(&strings(args)), "{args:?}");
    }
}

/// #12: `--in DIR` runs Hermes in DIR, and `-w` in a worktree folder: the folder rule refuses both.
#[test]
fn review_12_hermes_folder_rule_follows_in_and_refuses_worktrees() {
    let home = TempDir::new();
    let t = now_secs();
    hermes_db(
        home.path(),
        &[
            ("g-w", "cli", "/w", t + 1.0, None, None, None, 2, ""),
            ("g-other", "cli", "/other", t + 1.0, None, None, None, 2, ""),
            ("g-sub", "cli", "/w/sub", t + 1.0, None, None, None, 2, ""),
        ],
    );
    let with = |args: &[&str]| PodView {
        args: strings(args),
        ..pod_of(&home, 4242)
    };
    // round 2: another folder's pods are not this pod's rivals, so `--in` elsewhere refuses
    // (the folder is still read: g-w in /w is not taken either)
    assert!(hermes().find(&with(&["--in", "/other"])).unwrap().is_none());
    assert!(hermes().find(&with(&["--in=sub"])).unwrap().is_none());
    assert!(hermes().find(&with(&["-w"])).unwrap().is_none());
    assert!(hermes()
        .find(&with(&["chat", "--worktree"]))
        .unwrap()
        .is_none());
}

/// #13: `--load` resumes too; a named resume plus `-c` is unnamed; nothing after `--` is a flag.
#[test]
fn review_13_mixed_flags_and_double_dash() {
    let g = grok();
    for args in [
        &["--load", "my title"][..],
        &["--load"],
        &["-r", UUID, "-c"],
    ] {
        assert!(
            names_none(&g, args) && g.resumes_unnamed(&strings(args)),
            "grok {args:?}"
        );
    }
    let args = &["-r", UUID, "-c"][..];
    assert!(
        names_none(&qwen(), args) && qwen().resumes_unnamed(&strings(args)),
        "qwen"
    );
    // after `--` everything is the prompt
    let args = &["--", "-r", UUID][..];
    assert!(
        names_none(&g, args) && !g.resumes_unnamed(&strings(args)),
        "grok --"
    );
    assert!(
        !qwen().interactive(&strings(&["--", "-i"])),
        "qwen: `-i` after -- is a one-shot prompt"
    );
}

// ---- review round 2 ----

/// r2 #1: a pod started in DIR is not a rival of `hermes --in DIR` started elsewhere (rivals
/// share the pod's cwd), so the folder rule refuses when `--in` names another folder.
#[test]
#[cfg(unix)]
fn r2_01_hermes_in_another_folder_refuses_the_folder_rule() {
    let home = TempDir::new();
    let t = now_secs();
    hermes_db(
        home.path(),
        &[
            ("s-1", "cli", "/other", t + 2.0, None, None, None, 2, ""),
            ("g-w", "cli", "/w", t + 2.0, None, None, None, 2, ""),
        ],
    );
    let with = |args: &[&str]| PodView {
        args: strings(args),
        ..pod_of(&home, 4242)
    };
    assert!(
        hermes().find(&with(&["--in", "/other"])).unwrap().is_none(),
        "s-1 may be another pod's"
    );
    assert_eq!(
        hermes().find(&with(&["--in", "."])).unwrap().unwrap().sid,
        "g-w",
        "--in the pod's own folder"
    );
    // an exact lease still names the session
    hermes_leases(home.path(), &[(4242, "s-1", t + 1.0)]);
    assert_eq!(
        hermes()
            .find(&with(&["--in", "/other"]))
            .unwrap()
            .unwrap()
            .sid,
        "s-1"
    );
}

/// r2 #2: yargs reads `--fork=false` as no fork; any value but true/false names nothing.
#[test]
fn r2_02_fork_false_is_no_fork() {
    let k = kilo(Path::new(""));
    let o = OpenCode::new(Path::new(""), Path::new(""));
    let both: [&dyn Agent; 2] = [&k, &o];
    for a in both {
        assert!(
            a.resumes_unnamed(&strings(&["-c", "--fork=false"])),
            "{} -c",
            a.name()
        );
        assert_eq!(
            a.recorded_id(&strings(&["-s", "ses_orig", "--fork=false"]))
                .as_deref(),
            Some("ses_orig"),
            "{}",
            a.name()
        );
        let maybe = &["-s", "ses_orig", "--fork=maybe"][..];
        assert!(
            names_none(a, maybe) && a.resumes_unnamed(&strings(maybe)),
            "{} =maybe",
            a.name()
        );
        let yes = &["-s", "ses_orig", "--fork=true"][..];
        assert!(
            names_none(a, yes) && !a.resumes_unnamed(&strings(yes)),
            "{} =true",
            a.name()
        );
    }
    assert!(k.resumes_unnamed(&strings(&["-c", "--cloud-fork=false"])));
    let args = strings(&["-r", UUID, "--fork-session=false"]);
    assert_eq!(grok().recorded_id(&args).as_deref(), Some(UUID));
    assert_eq!(qwen().recorded_id(&args).as_deref(), Some(UUID));
}

/// r2 #3: a cluster whose last letter takes a value with nothing attached takes the next word:
/// kept with the cluster, or dropped with it.
#[test]
fn r2_03_cluster_ending_in_a_value_flag_takes_the_next_word() {
    let sid = info("SID");
    assert_eq!(
        kimi().resume_argv("kimi", &strings(&["-ym", "k2"]), &sid),
        ["kimi", "-ym", "k2", "-S", "SID"]
    );
    assert_eq!(
        hermes().resume_argv("hermes", &strings(&["chat", "-vq", "hello"]), &sid),
        ["hermes", "chat", "--resume", "SID"]
    );
    assert_eq!(
        hermes().resume_argv("hermes", &strings(&["chat", "-vc", "my chat"]), &sid),
        ["hermes", "chat", "--resume", "SID"]
    );
    let o = super::with_help(
        OpenCode::new(Path::new(""), Path::new("")),
        |a| &mut a.0,
        super::YARGS_HELP,
        "opencode",
    );
    assert_eq!(
        o.resume_argv("opencode", &strings(&["-cs", "ses_old", "--fork"]), &sid),
        ["opencode", "-s", "SID"]
    );
}

/// r2 #4: positionals reads a bare value flag the way clean does: `--resume -m x` has no prompt.
#[test]
fn r2_04_bare_value_flag_before_a_flag_is_still_interactive() {
    assert!(qwen().interactive(&strings(&["--resume", "-m", "qwen3-coder"])));
    assert!(qwen().interactive(&strings(&["-r", "-m", "qwen3-coder"])));
    let g = super::with_help(
        super::super::gemini::Gemini::new(Path::new(""), Path::new("")),
        |a| &mut a.0,
        super::GEMINI_HELP,
        "gemini",
    );
    assert!(g.interactive(&strings(&["--resume", "-m", "flash"])));
}

/// r2 #5: a dropped prompt flag takes its value even when the value starts with `-` (or is a
/// literal `--` until round 3, where `--` ends the options); a flag is not a value.
#[test]
fn r2_05_dropped_prompt_flag_takes_a_dash_value() {
    let sid = info("SID");
    let g = super::with_help(
        super::super::gemini::Gemini::new(Path::new(""), Path::new("")),
        |a| &mut a.0,
        super::GEMINI_HELP,
        "gemini",
    );
    assert_eq!(
        g.resume_argv(
            "gemini",
            &strings(&["-i", "-- fix bug", "-m", "flash"]),
            &sid
        ),
        ["gemini", "-m", "flash", "--resume", "SID"]
    );
    let o = super::with_help(
        OpenCode::new(Path::new(""), Path::new("")),
        |a| &mut a.0,
        super::YARGS_HELP,
        "opencode",
    );
    assert_eq!(
        o.resume_argv(
            "opencode",
            &strings(&["--prompt", "-- fix bug", "-m", "a/b"]),
            &sid
        ),
        ["opencode", "-m", "a/b", "-s", "SID"]
    );
    // round 3: a literal `--` is never a value; it ends the options, so nothing after it is kept
    assert_eq!(
        qwen().resume_argv("qwen", &strings(&["-i", "--", "-m", "x"]), &sid),
        ["qwen", "--resume", "SID"]
    );
    for args in [
        &["-i", "- hello", "-m", "x"][..],
        &["-i", "-- fix bug", "-m", "x"],
    ] {
        assert_eq!(
            qwen().resume_argv("qwen", &strings(args), &sid),
            ["qwen", "-m", "x", "--resume", "SID"],
            "{args:?}"
        );
    }
    assert_eq!(
        hermes().resume_argv("hermes", &strings(&["chat", "-q", "-- fix bug"]), &sid),
        ["hermes", "chat", "--resume", "SID"]
    );
    // #9 still holds: `-m` is a known flag, so a bare --resume takes nothing
    assert_eq!(
        qwen().resume_argv("qwen", &strings(&["--resume", "-m", "x"]), &sid),
        ["qwen", "-m", "x", "--resume", "SID"]
    );
}

// ---- review round 3 ----

/// r3 #1: pod A runs `hermes --in /other` from /w, pod B runs `hermes` in /other. A's real
/// folder is not in its pod file, so A must count as B's rival, or B takes A's session.
#[test]
fn r3_01_hermes_pod_with_in_is_a_rival_in_every_folder() {
    let t = now();
    let pod = |id, cwd: &str, args: &[&str], started: SystemTime| crate::state::Pod {
        id,
        agent: "hermes".into(),
        cwd: cwd.into(),
        args: strings(args),
        started: Some(started.into()),
        ..crate::state::Pod::default()
    };
    let pods = [
        pod(1, "/other", &[], t),
        pod(2, "/w", &["--in", "/other"], t + Duration::from_secs(1)),
        pod(3, "/w", &["--in=/x"], t),
        pod(4, "/w", &[], t),
    ];
    let ids: Vec<i32> = super::super::rivals(&pods, "hermes", "/other", 1)
        .iter()
        .map(|r| r.id)
        .collect();
    assert_eq!(
        ids,
        [2, 3],
        "pods with --in count everywhere; a plain pod in /w does not"
    );
    // the reviewer's sequence: A's session s-A (cwd /other) is born after both pods started
    let home = TempDir::new();
    hermes_db(
        home.path(),
        &[(
            "s-A",
            "cli",
            "/other",
            now_secs() + 2.0,
            None,
            None,
            None,
            2,
            "",
        )],
    );
    let b = PodView {
        cwd: "/other".into(),
        rivals: super::super::rivals(&pods, "hermes", "/other", 1),
        ..pod_of(&home, 4242)
    };
    assert!(ambiguous(&hermes().find(&b)), "pod B took pod A's session");
}

/// r3 #2: yargs reads `--fork false` and `--no-fork` as off; the last one wins.
#[test]
fn r3_02_fork_switch_values_negations_and_last_wins() {
    let k = kilo(Path::new(""));
    let o = OpenCode::new(Path::new(""), Path::new(""));
    let both: [&dyn Agent; 2] = [&k, &o];
    for a in both {
        for off in [
            &["--fork", "false"][..],
            &["--no-fork"],
            &["--fork", "--no-fork"],
            &["--no-fork", "--fork=false"],
        ] {
            let mut args = vec!["-s", "ses_orig"];
            args.extend_from_slice(off);
            assert_eq!(
                a.recorded_id(&strings(&args)).as_deref(),
                Some("ses_orig"),
                "{} {args:?}",
                a.name()
            );
            let mut cont = vec!["-c"];
            cont.extend_from_slice(off);
            assert!(a.resumes_unnamed(&strings(&cont)), "{} {cont:?}", a.name());
        }
        for on in [&["--fork", "true"][..], &["--no-fork", "--fork"]] {
            let mut args = vec!["-s", "ses_orig"];
            args.extend_from_slice(on);
            assert!(
                names_none(a, &args) && !a.resumes_unnamed(&strings(&args)),
                "{} {args:?}",
                a.name()
            );
        }
    }
    assert!(k.resumes_unnamed(&strings(&["-c", "--no-cloud-fork"])));
    assert!(k.resumes_unnamed(&strings(&["-c", "--cloud-fork", "false"])));
    for args in [
        &["-r", UUID, "--fork-session", "false"][..],
        &["-r", UUID, "--no-fork-session"],
    ] {
        assert_eq!(
            qwen().recorded_id(&strings(args)).as_deref(),
            Some(UUID),
            "qwen {args:?}"
        );
        assert_eq!(
            grok().recorded_id(&strings(args)).as_deref(),
            Some(UUID),
            "grok {args:?}"
        );
    }
}

/// r3 #3-#5: after a value flag the next word is its value unless it is a flag by syntax
/// (`-x`, `-xyz`, `--long`, `--long=v`) or exactly `--`, which ends the options.
#[test]
fn r3_03_value_rule_is_syntactic_and_double_dash_ends_options() {
    let sid = info("SID");
    let c = super::with_help(super::claude(), |a| &mut a.0, super::CLAUDE_HELP, "claude");
    assert_eq!(
        c.resume_argv("claude", &strings(&["-r", "--", "--fix"]), &sid),
        ["claude", "--resume", "SID"]
    );
    assert_eq!(
        grok().resume_argv("grok", &strings(&["-r", "--", "--fix"]), &sid),
        ["grok", "--resume", "SID"]
    );
    let h = hermes();
    let cases: [(&[&str], &[&str]); 4] = [
        (
            &["chat", "-c", "--", "foo"],
            &["hermes", "chat", "--resume", "SID"],
        ),
        (
            &["chat", "-c", "-vm", "gpt-4"],
            &["hermes", "chat", "-vm", "gpt-4", "--resume", "SID"],
        ),
        (
            &["-c", "-vp", "coder"],
            &["hermes", "-vp", "coder", "--resume", "SID"],
        ),
        (
            &["chat", "-c", "--yolo"],
            &["hermes", "chat", "--yolo", "--resume", "SID"],
        ),
    ];
    for (args, want) in cases {
        assert_eq!(
            h.resume_argv("hermes", &strings(args), &sid),
            want,
            "{args:?}"
        );
    }
    assert_eq!(
        h.resume_argv("hermes", &strings(&["-c", "--tui"]), &sid),
        ["hermes", "--tui", "--resume", "SID"]
    );
    let q = qwen();
    assert!(
        !q.interactive(&strings(&["--resume", "--", "--fix"])),
        "a prompt after -- is one-shot"
    );
    assert_eq!(
        q.resume_argv("qwen", &strings(&["--resume", "--", "--fix"]), &sid),
        ["qwen", "--resume", "SID"]
    );
    assert!(q.interactive(&strings(&["--resume", "-ym", "qwen3-coder"])));
    assert_eq!(
        q.resume_argv("qwen", &strings(&["--resume", "-ym", "qwen3-coder"]), &sid),
        ["qwen", "-ym", "qwen3-coder", "--resume", "SID"]
    );
    assert_eq!(
        q.resume_argv("qwen", &strings(&["--resume", "--no-yolo"]), &sid),
        ["qwen", "--no-yolo", "--resume", "SID"]
    );
    assert_eq!(
        kimi().resume_argv("kimi", &strings(&["-S", "-ym", "k2"]), &sid),
        ["kimi", "-ym", "k2", "-S", "SID"]
    );
    // values that only look like flags: negative numbers, paths, prompts
    assert_eq!(
        q.resume_argv("qwen", &strings(&["-i", "-5", "-m", "x"]), &sid),
        ["qwen", "-m", "x", "--resume", "SID"]
    );
}
