//! Ported case for case from Go's `agents_test.go`, plus the cases Rust adds.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use rusqlite::Connection;
use serde_json::json;
#[cfg(unix)]
use serde_json::Value;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use super::claude::Claude;
use super::codex::Codex;
use super::gemini::Gemini;
use super::opencode::OpenCode;
use super::*;
#[cfg(unix)]
use crate::testutil::write_exe;
use crate::testutil::{env_lock, TempDir};

mod wave1;
mod wave2;

const CLAUDE_HELP: &str = "Usage: claude [options] [command] [prompt]

Options:
  -c, --continue                        Continue the most recent conversation
  -p, --print                           Print response and exit
  -r, --resume [value]                  Resume a conversation by session ID or
                                        --resume <id> to pick the session)
  --model <model>                       Model for the current session
  --allowedTools, --allowed-tools <tools...>  Tools to allow

Commands:
  mcp                                   Configure and manage MCP servers
  plugin|plugins                        Manage plugins
";

const CODEX_HELP: &str = "Usage: codex [OPTIONS] [PROMPT]

Commands:
  exec        Run Codex non-interactively [aliases: e]
  resume      Resume a previous interactive session

Options:
  -c, --config <key=value>
          Override a configuration value
  -m, --model <MODEL>
          Model the agent should use
";

const GEMINI_HELP: &str = "Usage: gemini [options] [command]

Commands:
  gemini mcp    Manage MCP servers

Options:
  -m, --model <string>               Model
  -i, --prompt-interactive <string>  Execute the provided prompt and continue in interactive mode
  -r, --resume <string>              Resume a previous session
  -p, --prompt <string>              Prompt
";

const YARGS_HELP: &str = "opencode [project]

Commands:
  opencode run [message..]     run opencode with a message
  opencode [project]           start opencode tui                    [default]

Options:
  -m, --model         model to use                                    [string]
  -c, --continue      continue the last session                      [boolean]
  -s, --session       session id to continue                          [string]
      --prompt        prompt to use                                   [string]
";

fn now() -> SystemTime {
    static NOW: OnceLock<SystemTime> = OnceLock::new();
    *NOW.get_or_init(SystemTime::now)
}

fn now_ms() -> i64 {
    unix_ms(now())
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|&a| a.to_owned()).collect()
}

fn write(path: impl AsRef<Path>, body: &str) {
    let path = path.as_ref();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

fn pod(home: Option<&Path>) -> PodView {
    PodView {
        rivals: Vec::new(),
        unknown_resume: false,
        child: 0,
        child_tree: Vec::new(),
        cwd: "/w".to_owned(),
        started: now(),
        args: Vec::new(),
        recorded: None,
        home: home.map(Path::to_path_buf),
        prompt_since: Some(now()),
    }
}

fn claude() -> Claude {
    Claude::new(Path::new("claude"), Path::new(""))
}

fn find(a: &dyn Agent, pod: &PodView) -> Option<Info> {
    a.find(pod).unwrap()
}

// ---- claude ----

#[test]
fn claude_reads_its_pid_file() {
    let home = TempDir::new();
    write(
        home.path().join("sessions/4242.json"),
        &json!({"pid": 4242, "sessionId": "s-1", "name": "chat", "status": "busy"}).to_string(),
    );
    write(home.path().join("projects/x/s-1.jsonl"), "");
    let p = PodView {
        rivals: Vec::new(),
        unknown_resume: false,
        child: 4242,
        ..pod(Some(home.path()))
    };
    let info = find(&claude(), &p).unwrap();
    assert_eq!((info.sid.as_str(), info.title.as_str()), ("s-1", "chat"));
    assert!(info.busy_known && info.busy && !info.empty, "{info:?}");
    assert!(info.active.is_some());
}

#[test]
fn claude_idle_and_empty_transcript() {
    let home = TempDir::new();
    write(
        home.path().join("sessions/7.json"),
        &json!({"pid": 7, "sessionId": "s-2", "status": "idle"}).to_string(),
    );
    let info = find(
        &claude(),
        &PodView {
            rivals: Vec::new(),
            unknown_resume: false,
            child: 7,
            ..pod(Some(home.path()))
        },
    )
    .unwrap();
    assert!(info.empty && !info.busy && info.busy_known, "{info:?}");
}

/// `CLAUDE_CODE_SKIP_PROMPT_HISTORY=1`: prompts were sent, but no transcript is on disk.
#[test]
fn claude_prompted_without_a_transcript_pins() {
    let home = TempDir::new();
    write(
        home.path().join("sessions/7.json"),
        &json!({"pid": 7, "sessionId": "s-2", "status": "idle", "promptedAt": 1_700_000_000_000_u64})
            .to_string(),
    );
    let p = PodView {
        child: 7,
        ..pod(Some(home.path()))
    };
    let info = find(&claude(), &p).unwrap();
    assert!(info.pinned && !info.pinned_why.is_empty(), "{info:?}");
    write(home.path().join("projects/x/s-2.jsonl"), "");
    let info = find(&claude(), &p).unwrap();
    assert!(!info.pinned && !info.empty, "saved: {info:?}");
}

#[test]
fn claude_remote_control_pins() {
    let home = TempDir::new();
    write(
        home.path().join("sessions/5.json"),
        &json!({"pid": 5, "sessionId": "s-4", "status": "idle", "bridgeSessionId": "session_01X"})
            .to_string(),
    );
    write(
        home.path().join("sessions/6.json"),
        &json!({"pid": 6, "sessionId": "s-5", "status": "idle"}).to_string(),
    );
    let c = claude();
    let on = find(
        &c,
        &PodView {
            rivals: Vec::new(),
            unknown_resume: false,
            child: 5,
            ..pod(Some(home.path()))
        },
    )
    .unwrap();
    let off = find(
        &c,
        &PodView {
            rivals: Vec::new(),
            unknown_resume: false,
            child: 6,
            ..pod(Some(home.path()))
        },
    )
    .unwrap();
    assert!(
        on.pinned && !on.pinned_why.is_empty() && !off.pinned,
        "{on:?} {off:?}"
    );
    assert!(on
        .pinned_why
        .starts_with("Remote Control is on (a phone or browser may be attached);"));
}

#[test]
fn claude_finds_child_in_tree() {
    let home = TempDir::new();
    write(
        home.path().join("sessions/9.json"),
        &json!({"pid": 9, "sessionId": "s-3"}).to_string(),
    );
    let p = PodView {
        rivals: Vec::new(),
        unknown_resume: false,
        child: 5,
        child_tree: vec![8, 9],
        ..pod(Some(home.path()))
    };
    assert_eq!(find(&claude(), &p).unwrap().sid, "s-3");
}

#[test]
fn claude_missing_status_is_unknown() {
    let home = TempDir::new();
    write(
        home.path().join("sessions/3.json"),
        &json!({"pid": 3, "sessionId": "s-6"}).to_string(),
    );
    let info = find(
        &claude(),
        &PodView {
            rivals: Vec::new(),
            unknown_resume: false,
            child: 3,
            ..pod(Some(home.path()))
        },
    )
    .unwrap();
    assert!(!info.busy_known && !info.busy, "{info:?}");
}

/// A pid file for another process must not lend its status or bridge to the matching one.
#[test]
fn claude_pid_files_do_not_leak() {
    let home = TempDir::new();
    write(home.path().join("sessions/8.json"), &json!({"pid": 999, "sessionId": "s-other", "status": "idle", "bridgeSessionId": "session_X", "name": "other"}).to_string());
    write(
        home.path().join("sessions/9.json"),
        &json!({"pid": 9, "sessionId": "s-9"}).to_string(),
    );
    let p = PodView {
        rivals: Vec::new(),
        unknown_resume: false,
        child: 5,
        child_tree: vec![8, 9],
        ..pod(Some(home.path()))
    };
    let info = find(&claude(), &p).unwrap();
    assert!(
        info.sid == "s-9" && !info.pinned && !info.busy_known && info.title.is_empty(),
        "{info:?}"
    );
}

#[test]
fn claude_no_pid_file_or_no_session_id_is_none() {
    let home = TempDir::new();
    write(
        home.path().join("sessions/2.json"),
        &json!({"pid": 2}).to_string(),
    );
    write(home.path().join("sessions/3.json"), "not json");
    for child in [1, 2, 3] {
        assert!(find(
            &claude(),
            &PodView {
                rivals: Vec::new(),
                unknown_resume: false,
                child,
                ..pod(Some(home.path()))
            }
        )
        .is_none());
    }
}

#[test]
fn claude_without_a_transcript_uses_updated_at() {
    let home = TempDir::new();
    write(
        home.path().join("sessions/4.json"),
        &json!({"pid": 4, "sessionId": "s-7", "updatedAt": 1_700_000_000_000_u64}).to_string(),
    );
    let info = find(
        &claude(),
        &PodView {
            rivals: Vec::new(),
            unknown_resume: false,
            child: 4,
            ..pod(Some(home.path()))
        },
    )
    .unwrap();
    assert_eq!(info.active, Some(from_unix_ms(1_700_000_000_000)));
}

// ---- codex ----

struct Row {
    id: &'static str,
    cwd: &'static str,
    created_at: i64,
    created_ms: i64,
    updated_ms: i64,
    source: &'static str,
    title: &'static str,
    first: &'static str,
    archived: i64,
}

fn row(
    id: &'static str,
    cwd: &'static str,
    created_ms: i64,
    updated_ms: i64,
    source: &'static str,
    title: &'static str,
    first: &'static str,
) -> Row {
    Row {
        id,
        cwd,
        created_at: 0,
        created_ms,
        updated_ms,
        source,
        title,
        first,
        archived: 0,
    }
}

/// A codex home with `state_5.sqlite` holding `rows`.
fn codex_db(rows: &[Row]) -> TempDir {
    let home = TempDir::new();
    write_threads(&home.path().join("state_5.sqlite"), rows);
    home
}

fn write_threads(db: &Path, rows: &[Row]) {
    let con = Connection::open(db).unwrap();
    con.execute_batch(
        "CREATE TABLE threads (id TEXT, cwd TEXT, created_at INTEGER, updated_at INTEGER,
 created_at_ms INTEGER, updated_at_ms INTEGER, source TEXT, title TEXT, first_user_message TEXT, archived INTEGER)",
    )
    .unwrap();
    for r in rows {
        con.execute(
            "INSERT INTO threads VALUES (?1,?2,?3,0,?4,?5,?6,?7,?8,?9)",
            rusqlite::params![
                r.id,
                r.cwd,
                r.created_at,
                r.created_ms,
                r.updated_ms,
                r.source,
                r.title,
                r.first,
                r.archived
            ],
        )
        .unwrap();
    }
}

fn codex() -> Codex {
    Codex::new(Path::new("codex"), Path::new(""))
}

#[test]
fn codex_picks_session_born_after_start() {
    let ms = now_ms();
    let home = codex_db(&[
        row(
            "old",
            "/w",
            ms - 3_600_000,
            ms - 3_600_000,
            "cli",
            "old",
            "",
        ),
        row("new", "/w", ms + 1000, ms + 5000, "cli", "", "hello there"),
        row("bot", "/w", ms + 2000, ms + 2000, "exec", "", ""),
        row("far", "/elsewhere", ms + 1000, ms + 1000, "cli", "", ""),
    ]);
    let info = find(&codex(), &pod(Some(home.path()))).unwrap();
    assert!(
        info.sid == "new" && info.title == "hello there" && !info.busy_known,
        "{info:?}"
    );
    assert_eq!(info.active, Some(from_unix_ms(ms + 5000)));
}

#[test]
fn codex_refuses_to_guess() {
    let ms = now_ms();
    let home = codex_db(&[
        row("a", "/w", ms + 1000, ms, "cli", "", ""),
        row("b", "/w", ms + 2000, ms, "cli", "", ""),
    ]);
    let err = codex().find(&pod(Some(home.path()))).unwrap_err();
    assert!(matches!(err, FindError::Ambiguous(_)), "{err}");
    assert!(
        err.to_string().starts_with("ambiguous: 2 codex sessions"),
        "{err}"
    );
}

#[test]
fn codex_falls_back_to_recorded_id() {
    let ms = now_ms();
    let home = codex_db(&[row("old", "/w", ms - 9_000_000, ms, "cli", "x", "")]);
    let p = PodView {
        rivals: Vec::new(),
        unknown_resume: false,
        recorded: Some("old".to_owned()),
        ..pod(Some(home.path()))
    };
    assert_eq!(find(&codex(), &p).unwrap().sid, "old");
}

/// Pod A was thawed (started = thaw time, recorded = A's id); pod B then started in the same
/// folder. A's next freeze must not take B's fresh session for its own.
#[test]
fn recorded_pod_refuses_another_fresh_session() {
    let ms = now_ms();
    let _env = env_lock();
    let home = codex_db(&[
        row("A", "/w", ms - 3_600_000, ms, "cli", "", ""),
        row("B", "/w", ms + 1000, ms + 1000, "cli", "", ""),
    ]);
    let p = PodView {
        rivals: Vec::new(),
        unknown_resume: false,
        recorded: Some("A".to_owned()),
        ..pod(Some(home.path()))
    };
    let err = codex().find(&p).unwrap_err();
    assert!(matches!(err, FindError::Ambiguous(_)), "codex: {err}");
    assert!(err
        .to_string()
        .contains("another codex session (B) started in this folder since this pod resumed A"));

    let ghome = TempDir::new();
    gemini_chat(
        &ghome,
        "p1",
        "/w",
        "session-a.jsonl",
        "g-a",
        now() - Duration::from_secs(3600),
    );
    gemini_chat(
        &ghome,
        "p1",
        "/w",
        "session-b.jsonl",
        "g-b",
        now() + Duration::from_secs(1),
    );
    let p = PodView {
        rivals: Vec::new(),
        unknown_resume: false,
        recorded: Some("g-a".to_owned()),
        ..pod(Some(ghome.path()))
    };
    assert!(
        matches!(gemini().find(&p), Err(FindError::Ambiguous(_))),
        "gemini"
    );

    // The opencode part runs a fake shell script, so it is Unix only.
    #[cfg(unix)]
    {
        let (o, dir) = fake_opencode(&[
            json!({"id": "ses_a", "created": ms - 999_999, "updated": ms}),
            json!({"id": "ses_b", "created": ms + 500, "updated": ms + 900}),
        ]);
        let p = PodView {
            rivals: Vec::new(),
            unknown_resume: false,
            cwd: dir.path().to_str().unwrap().to_owned(),
            recorded: Some("ses_a".to_owned()),
            ..pod(None)
        };
        assert!(
            matches!(o.find(&p), Err(FindError::Ambiguous(_))),
            "opencode"
        );
    }
}

#[test]
fn codex_missing_store_is_none() {
    let home = TempDir::new();
    assert!(find(&codex(), &pod(Some(home.path()))).is_none());
    assert!(find(&codex(), &pod(Some(&home.path().join("none")))).is_none());
}

#[test]
fn codex_store_without_threads_is_a_store_error() {
    let home = TempDir::new();
    Connection::open(home.path().join("state_1.sqlite"))
        .unwrap()
        .execute_batch("CREATE TABLE other (x)")
        .unwrap();
    let err = codex().find(&pod(Some(home.path()))).unwrap_err();
    assert!(matches!(err, FindError::Store(_)), "{err}");
}

#[test]
fn codex_takes_the_highest_numbered_store() {
    let ms = now_ms();
    let home = TempDir::new();
    write_threads(
        &home.path().join("state_9.sqlite"),
        &[row("nine", "/w", ms + 1000, ms, "cli", "", "")],
    );
    write_threads(
        &home.path().join("state_10.sqlite"),
        &[row("ten", "/w", ms + 1000, ms, "cli", "", "")],
    );
    write_threads(
        &home.path().join("state_2.sqlite"),
        &[row("two", "/w", ms + 1000, ms, "cli", "", "")],
    );
    assert_eq!(find(&codex(), &pod(Some(home.path()))).unwrap().sid, "ten");
}

#[test]
fn codex_seconds_fallback_and_archived_rows() {
    let ms = now_ms();
    let mut by_seconds = row("secs", "/w", 0, 0, "cli", "", "");
    by_seconds.created_at = ms / 1000 + 5;
    let mut gone = row("gone", "/w", ms + 1000, ms, "cli", "", "");
    gone.archived = 1;
    let home = codex_db(&[by_seconds, gone]);
    assert_eq!(find(&codex(), &pod(Some(home.path()))).unwrap().sid, "secs");
}

#[test]
fn codex_title_is_cut_to_60_characters() {
    let ms = now_ms();
    let long = "ü".repeat(70);
    let home = codex_db(&[row(
        "t",
        "/w",
        ms + 1000,
        ms,
        "cli",
        Box::leak(long.into_boxed_str()),
        "",
    )]);
    assert_eq!(
        find(&codex(), &pod(Some(home.path())))
            .unwrap()
            .title
            .chars()
            .count(),
        60
    );
}

#[test]
#[cfg(unix)]
fn codex_opens_a_folder_named_with_uri_characters() {
    let ms = now_ms();
    let root = TempDir::new();
    let home = root.path().join("a?b#c%20d");
    fs::create_dir(&home).unwrap();
    write_threads(
        &home.join("state_5.sqlite"),
        &[row("odd", "/w", ms + 1000, ms, "cli", "", "")],
    );
    assert_eq!(find(&codex(), &pod(Some(&home))).unwrap().sid, "odd");
}

fn dir_names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

/// The store is opened read only: in the default journal mode no -journal, -wal or -shm file
/// appears next to it. (A WAL-mode store gets -wal and -shm on open, as with Go's `mode=ro`:
/// SQLite needs them to read while Codex writes; see PORTING.md.)
#[test]
fn codex_find_creates_no_sqlite_side_files() {
    let ms = now_ms();
    let home = codex_db(&[row("s", "/w", ms + 1000, ms, "cli", "", "")]);
    let before = dir_names(home.path());
    assert_eq!(before, ["state_5.sqlite"]);
    assert_eq!(find(&codex(), &pod(Some(home.path()))).unwrap().sid, "s");
    assert_eq!(dir_names(home.path()), before, "find left files behind");
}

// ---- gemini ----

fn gemini() -> Gemini {
    Gemini::new(Path::new("gemini"), Path::new(""))
}

fn rfc3339(t: SystemTime) -> String {
    OffsetDateTime::from(t).format(&Rfc3339).unwrap()
}

fn gemini_chat(home: &TempDir, proj: &str, cwd: &str, file: &str, sid: &str, start: SystemTime) {
    write(
        home.path().join("tmp").join(proj).join(".project_root"),
        cwd,
    );
    let head = json!({"sessionId": sid, "startTime": rfc3339(start), "kind": "main"});
    write(
        home.path().join("tmp").join(proj).join("chats").join(file),
        &format!("{head}\n"),
    );
}

#[test]
fn gemini_reads_chat_files_for_this_folder() {
    let home = TempDir::new();
    let start = now() + Duration::from_secs(1);
    gemini_chat(&home, "p1", "/w", "session-a.jsonl", "g-1", start);
    gemini_chat(&home, "p2", "/other", "session-b.jsonl", "g-2", start);
    assert_eq!(find(&gemini(), &pod(Some(home.path()))).unwrap().sid, "g-1");
}

/// Live test 2026-12-04: Gemini 0.72 deletes a chat it judges not resumable (a cancelled
/// prompt with no reply) when it exits, so a freeze can outlive its session.
#[test]
fn gemini_session_gone_only_when_the_folder_has_no_such_chat() {
    let home = TempDir::new();
    let g = gemini();
    gemini_chat(&home, "p1", "/w", "session-a.jsonl", "g-1", now());
    assert!(
        !g.session_gone(Some(home.path()), "/w", "g-1"),
        "chat is there"
    );
    assert!(
        g.session_gone(Some(home.path()), "/w", "g-9"),
        "no chat g-9"
    );
    fs::remove_file(home.path().join("tmp/p1/chats/session-a.jsonl")).unwrap();
    assert!(
        g.session_gone(Some(home.path()), "/w", "g-1"),
        "chat deleted"
    );
    // no project for this folder, or no home: cryopod cannot tell, so it keeps the resume
    assert!(!g.session_gone(Some(home.path()), "/elsewhere", "g-1"));
    assert!(!g.session_gone(Some(&home.path().join("missing")), "/w", "g-1"));
    assert!(
        !codex().session_gone(Some(home.path()), "/w", "g-1"),
        "default: kept"
    );
}

/// Review of 69d0be4 #1: a chat file that parses but names no session cannot be ruled out as
/// the pod's chat, so cryopod cannot tell, and keeps the resume.
#[test]
fn gemini_session_gone_cannot_tell_with_a_chat_that_names_no_session() {
    let home = TempDir::new();
    gemini_chat(&home, "p1", "/w", "session-a.jsonl", "", now());
    assert!(!gemini().session_gone(Some(home.path()), "/w", "g-1"));
}

/// Live test 2026-12-04: opencode 1.18 shows an update dialog on start, which eats the key
/// that thaws it. The thaw sets opencode's own switch; a first start keeps the user's env.
#[test]
fn opencode_thaw_turns_off_the_update_dialog() {
    let b = Path::new("");
    assert_eq!(
        OpenCode::new(b, b).thaw_env(),
        [("OPENCODE_DISABLE_AUTOUPDATE", "1")]
    );
    assert_eq!(OpenCode::kilo(b, b).thaw_env(), [], "kilo: switch unknown");
    assert_eq!(codex().thaw_env(), []);
}

#[test]
fn gemini_ignores_old_session_and_falls_back_to_recorded() {
    let home = TempDir::new();
    gemini_chat(
        &home,
        "p1",
        "/w",
        "session-old.jsonl",
        "g-old",
        now() - Duration::from_secs(3600),
    );
    gemini_chat(
        &home,
        "p1",
        "/w",
        "session-new.jsonl",
        "g-new",
        now() + Duration::from_secs(1),
    );
    assert_eq!(
        find(&gemini(), &pod(Some(home.path()))).unwrap().sid,
        "g-new"
    );
    // only the old one exists: not new, and not recorded -> nothing
    let home2 = TempDir::new();
    gemini_chat(
        &home2,
        "p1",
        "/w",
        "session-old.jsonl",
        "g-old",
        now() - Duration::from_secs(3600),
    );
    assert!(find(&gemini(), &pod(Some(home2.path()))).is_none());
    let p = PodView {
        rivals: Vec::new(),
        unknown_resume: false,
        recorded: Some("g-old".to_owned()),
        ..pod(Some(home2.path()))
    };
    assert_eq!(find(&gemini(), &p).unwrap().sid, "g-old");
}

#[test]
fn gemini_ambiguous_and_missing_home() {
    let home = TempDir::new();
    gemini_chat(
        &home,
        "p1",
        "/w",
        "session-a.jsonl",
        "g-a",
        now() + Duration::from_secs(1),
    );
    gemini_chat(
        &home,
        "p1",
        "/w",
        "session-b.jsonl",
        "g-b",
        now() + Duration::from_secs(2),
    );
    assert!(matches!(
        gemini().find(&pod(Some(home.path()))),
        Err(FindError::Ambiguous(_))
    ));
    let none = TempDir::new();
    assert!(find(&gemini(), &pod(Some(&none.path().join("none")))).is_none());
}

#[test]
fn gemini_skips_subagent_chats_bad_times_and_reads_whole_json_files() {
    let home = TempDir::new();
    let fresh = rfc3339(now() + Duration::from_secs(1));
    write(home.path().join("tmp/p/.project_root"), "/w\n");
    let chats = home.path().join("tmp/p/chats");
    write(
        chats.join("session-sub.jsonl"),
        &format!(
            "{}\n",
            json!({"sessionId": "g-sub", "startTime": fresh, "kind": "subagent"})
        ),
    );
    write(
        chats.join("session-bad.jsonl"),
        &format!(
            "{}\n",
            json!({"sessionId": "g-bad", "startTime": "yesterday"})
        ),
    );
    write(
        chats.join("session-w.json"),
        &serde_json::to_string_pretty(
            &json!({"sessionId": "g-w", "startTime": fresh, "messages": [1, 2]}),
        )
        .unwrap(),
    );
    write(
        chats.join("other.json"),
        &json!({"sessionId": "g-x", "startTime": fresh}).to_string(),
    );
    assert_eq!(find(&gemini(), &pod(Some(home.path()))).unwrap().sid, "g-w");
}

// ---- opencode ----

/// A fake `opencode` that prints `rows`; the folder is also the rows' directory when a row has none.
#[cfg(unix)]
fn fake_opencode(rows: &[Value]) -> (OpenCode, TempDir) {
    let dir = TempDir::new();
    let d = dir.path().to_str().unwrap();
    let rows: Vec<Value> = rows
        .iter()
        .map(|r| {
            let mut r = r.clone();
            match r.get("directory").and_then(Value::as_str) {
                None => r["directory"] = json!(d),
                // "@/x" is "x" inside the fake's own folder
                Some(rel) if rel.starts_with('@') => {
                    r["directory"] = json!(format!("{d}{}", &rel[1..]));
                }
                Some(_) => {}
            }
            r
        })
        .collect();
    let bin = dir.path().join("opencode");
    write_exe(
        &bin,
        &format!("#!/bin/sh\ncat <<'X'\n{}\nX\n", Value::Array(rows)),
    );
    let mut a = OpenCode::new(&bin, Path::new(""));
    a.0.set_help(YARGS_HELP, "opencode");
    (a, dir)
}

#[cfg(unix)]
fn oc_pod(dir: &TempDir) -> PodView {
    PodView {
        rivals: Vec::new(),
        unknown_resume: false,
        cwd: dir.path().to_str().unwrap().to_owned(),
        ..pod(None)
    }
}

#[test]
#[cfg(unix)]
fn opencode_uses_session_list() {
    let _env = env_lock();
    let ms = now_ms();
    let (a, dir) = fake_opencode(&[
        json!({"id": "ses_new", "title": "t", "created": ms + 500, "updated": ms + 900}),
        json!({"id": "ses_old", "title": "o", "created": ms - 999_999, "updated": ms}),
    ]);
    let info = find(&a, &oc_pod(&dir)).unwrap();
    assert_eq!((info.sid.as_str(), info.title.as_str()), ("ses_new", "t"));
    assert_eq!(info.active, Some(from_unix_ms(ms + 900)));
}

#[test]
#[cfg(unix)]
fn opencode_filters_folder_and_age() {
    let _env = env_lock();
    let ms = now_ms();
    let other = TempDir::new();
    let o = other.path().to_str().unwrap();
    let (a, dir) = fake_opencode(&[
        json!({"id": "ses_other", "created": ms + 500, "updated": ms + 900, "directory": o}),
        json!({"id": "ses_old", "created": ms - 999_999, "updated": ms, "directory": o}),
    ]);
    // rows are in another folder only: nothing for this pod
    assert!(find(&a, &oc_pod(&dir)).is_none());
    let (a, dir) = fake_opencode(&[
        json!({"id": "ses_old", "created": ms - 999_999, "updated": ms}),
        json!({"id": "ses_x", "created": ms + 1, "directory": o}),
    ]);
    assert!(find(&a, &oc_pod(&dir)).is_none());
}

#[test]
#[cfg(unix)]
fn opencode_ignores_old_session_in_same_folder() {
    let _env = env_lock();
    let ms = now_ms();
    let (a, dir) =
        fake_opencode(&[json!({"id": "ses_old", "created": ms - 999_999, "updated": ms})]);
    assert!(find(&a, &oc_pod(&dir)).is_none());
    let p = PodView {
        rivals: Vec::new(),
        unknown_resume: false,
        recorded: Some("ses_old".to_owned()),
        ..oc_pod(&dir)
    };
    assert_eq!(find(&a, &p).unwrap().sid, "ses_old");
}

#[test]
#[cfg(unix)]
fn opencode_ambiguous_and_missing_binary() {
    let _env = env_lock();
    let ms = now_ms();
    let (a, dir) = fake_opencode(&[
        json!({"id": "a", "created": ms + 100}),
        json!({"id": "b", "created": ms + 200}),
    ]);
    assert!(matches!(
        a.find(&oc_pod(&dir)),
        Err(FindError::Ambiguous(_))
    ));
    let mut m = OpenCode::new(&dir.path().join("missing"), Path::new(""));
    m.0.set_help(YARGS_HELP, "opencode");
    assert!(find(&m, &oc_pod(&dir)).is_none());
}

#[test]
#[cfg(unix)]
fn opencode_project_argument_names_the_folder_and_the_env_overrides_the_binary() {
    let _env = env_lock();
    let ms = now_ms();
    let (a, dir) =
        fake_opencode(&[json!({"id": "ses_p", "created": ms + 1, "directory": "@/proj"})]);
    // the fake runs in the pod's folder, which must exist
    let deep = dir.path().join("a/b");
    fs::create_dir_all(&deep).unwrap();
    let p = PodView {
        rivals: Vec::new(),
        unknown_resume: false,
        args: strings(&["../x/../../proj/."]),
        cwd: deep.to_str().unwrap().to_owned(),
        ..pod(None)
    };
    assert_eq!(find(&a, &p).unwrap().sid, "ses_p");
    let abs = format!("{}/proj", dir.path().display());
    let p = PodView {
        rivals: Vec::new(),
        unknown_resume: false,
        args: vec![abs.clone()],
        ..oc_pod(&dir)
    };
    assert_eq!(find(&a, &p).unwrap().sid, "ses_p");

    let missing = OpenCode::new(&dir.path().join("missing"), Path::new(""));
    std::env::set_var("CRYOPOD_OPENCODE_BIN", dir.path().join("opencode"));
    let found = find(
        &missing,
        &PodView {
            rivals: Vec::new(),
            unknown_resume: false,
            args: vec![abs],
            ..oc_pod(&dir)
        },
    );
    std::env::remove_var("CRYOPOD_OPENCODE_BIN");
    assert_eq!(found.unwrap().sid, "ses_p");
}

#[test]
#[cfg(unix)]
fn opencode_output_times_out_and_kills() {
    let mut cmd = Command::new("sh");
    cmd.args(["-c", "sleep 30"]);
    let t = std::time::Instant::now();
    let slow = opencode::output(cmd, Duration::from_millis(200));
    assert_eq!(
        slow.map_err(|e| e.kind()),
        Err(std::io::ErrorKind::TimedOut)
    );
    assert!(t.elapsed() < Duration::from_secs(10));
    let mut ok = Command::new("sh");
    ok.args(["-c", "echo hi"]);
    assert_eq!(
        opencode::output(ok, Duration::from_secs(10)).unwrap(),
        b"hi\n"
    );
    let mut failing = Command::new("sh");
    failing.args(["-c", "echo hi; exit 3"]);
    let failed = opencode::output(failing, Duration::from_secs(10));
    assert!(failed.is_err_and(|e| e.kind() != std::io::ErrorKind::TimedOut));
}

/// Live test 2026-12-04: on a loaded Mac `opencode session list` took 31 to 40 s, past the
/// 30 s deadline, and the freeze said "session id: not found". It now says what happened.
#[test]
#[cfg(unix)]
fn opencode_slow_session_list_says_it_timed_out() {
    let _env = env_lock();
    let dir = TempDir::new();
    let bin = dir.path().join("opencode");
    write_exe(&bin, "#!/bin/sh\nexec sleep 30\n");
    let mut a = OpenCode::new(&bin, Path::new(""));
    a.0.set_help(YARGS_HELP, "opencode");
    a.1 = Duration::from_millis(200);
    match a.find(&oc_pod(&dir)) {
        Err(FindError::Store(why)) => assert!(why.contains("did not answer within"), "{why}"),
        other => panic!("want a timeout error, got {other:?}"),
    }
}

#[cfg(unix)]
use std::process::Command;

// ---- shared ----

fn with_help<A>(mut a: A, base: impl FnOnce(&mut A) -> &mut Base, text: &str, prog: &str) -> A {
    base(&mut a).set_help(text, prog);
    a
}

type Case<'a> = (&'a str, Box<dyn Agent>, Vec<&'a str>, Info, Vec<&'a str>);

#[test]
fn resume_argv() {
    let b = Path::new("");
    let cases: Vec<Case<'_>> = vec![
        (
            "claude",
            Box::new(with_help(
                Claude::new(b, b),
                |a| &mut a.0,
                CLAUDE_HELP,
                "claude",
            )),
            vec!["--model", "opus", "fix it"],
            Info {
                sid: "SID".into(),
                ..Info::default()
            },
            vec!["claude", "--model", "opus", "--resume", "SID"],
        ),
        (
            "claude empty",
            Box::new(with_help(
                Claude::new(b, b),
                |a| &mut a.0,
                CLAUDE_HELP,
                "claude",
            )),
            vec!["--model", "opus", "fix it"],
            Info {
                sid: "SID".into(),
                empty: true,
                ..Info::default()
            },
            vec!["claude", "--model", "opus"],
        ),
        (
            "codex",
            Box::new(with_help(
                Codex::new(b, b),
                |a| &mut a.0,
                CODEX_HELP,
                "codex",
            )),
            vec!["resume", "OLD", "-m", "gpt"],
            Info {
                sid: "SID".into(),
                ..Info::default()
            },
            // the fixture's `resume` takes no -c, so no update switch (see the codex test below)
            vec!["codex", "resume", "SID", "-m", "gpt"],
        ),
        (
            "gemini",
            Box::new(with_help(
                Gemini::new(b, b),
                |a| &mut a.0,
                GEMINI_HELP,
                "gemini",
            )),
            vec!["-i", "hello", "-m", "flash"],
            Info {
                sid: "SID".into(),
                ..Info::default()
            },
            vec!["gemini", "-m", "flash", "--resume", "SID"],
        ),
        (
            "gemini empty",
            Box::new(with_help(
                Gemini::new(b, b),
                |a| &mut a.0,
                GEMINI_HELP,
                "gemini",
            )),
            vec!["-i", "hello", "-m", "flash"],
            Info {
                sid: "SID".into(),
                empty: true,
                ..Info::default()
            },
            vec!["gemini", "-m", "flash"],
        ),
        (
            "opencode",
            Box::new(with_help(
                OpenCode::new(b, b),
                |a| &mut a.0,
                YARGS_HELP,
                "opencode",
            )),
            vec!["myproj", "--prompt", "hi", "-m", "a/b"],
            Info {
                sid: "SID".into(),
                ..Info::default()
            },
            vec!["opencode", "myproj", "-m", "a/b", "-s", "SID"],
        ),
    ];
    for (label, agent, args, info, want) in cases {
        let got = agent.resume_argv(agent.name(), &strings(&args), &info);
        assert_eq!(got, want, "{label}");
    }
}

#[test]
fn codex_resume_drops_flags_resume_does_not_take() {
    let a = with_help(codex(), |a| &mut a.0, CODEX_HELP, "codex");
    // the fixture's `resume` lists only -m/--model, so -c and its value go
    let got = a.resume_argv(
        "codex",
        &strings(&["-c", "k=v", "--last", "-m", "gpt"]),
        &Info {
            sid: "S".into(),
            ..Info::default()
        },
    );
    assert_eq!(got, ["codex", "resume", "S", "-m", "gpt"]);
}

/// Live test 2026-12-04: codex 0.162 opens on an update menu with "Update now" selected, so
/// an Enter that thaws would run its installer. Its `resume` takes `-c` (its help lists it),
/// so the thaw turns the check off; a `resume` without `-c` gets nothing it would reject.
#[test]
fn codex_thaw_turns_off_the_update_menu_when_resume_takes_c() {
    let mut a = codex();
    a.0.load = Box::new(|sub| {
        help::parse(
            if sub.is_empty() {
                CODEX_HELP
            } else {
                "Options:\n  -c, --config <key=value>  c\n  -m, --model <MODEL>  m\n"
            },
            "codex",
        )
    });
    let got = a.resume_argv(
        "codex",
        &strings(&["-m", "gpt"]),
        &Info {
            sid: "S".into(),
            ..Info::default()
        },
    );
    assert_eq!(
        got,
        [
            "codex",
            "resume",
            "S",
            "-m",
            "gpt",
            "-c",
            "check_for_update_on_startup=false"
        ]
    );
}

/// Codex with `resume`'s help set to `resume_help`.
fn codex_resume_help(resume_help: &'static str) -> Codex {
    let mut a = codex();
    a.0.load = Box::new(move |sub| {
        help::parse(
            if sub.is_empty() {
                CODEX_HELP
            } else {
                resume_help
            },
            "codex",
        )
    });
    a
}

/// Review of 69d0be4 #2 and #3: a thawed pod's args already hold the switch, so the next
/// freeze must not add it twice; and only a `-c` or `--config` that takes a value is used.
#[test]
fn codex_update_switch_once_per_resume_and_only_as_a_config_flag() {
    let info = Info {
        sid: "S".into(),
        ..Info::default()
    };
    let both = codex_resume_help("Options:\n  -c, --config <key=value>  c\n  -m, --model <M>  m\n");
    let thawed = strings(&[
        "resume",
        "OLD",
        "-c",
        "model_reasoning_effort=low",
        "-c",
        "check_for_update_on_startup=false",
    ]);
    assert_eq!(
        both.resume_argv("codex", &thawed, &info),
        [
            "codex",
            "resume",
            "S",
            "-c",
            "model_reasoning_effort=low",
            "-c",
            "check_for_update_on_startup=false"
        ]
    );
    let long = codex_resume_help("Options:\n  --config <key=value>  c\n");
    assert_eq!(
        long.resume_argv("codex", &[], &info),
        [
            "codex",
            "resume",
            "S",
            "--config",
            "check_for_update_on_startup=false"
        ]
    );
    let switch = codex_resume_help("Options:\n  -c, --continue  keep going\n");
    assert_eq!(
        switch.resume_argv("codex", &[], &info),
        ["codex", "resume", "S"]
    );
}

#[test]
fn interactive_and_recorded() {
    let none = Path::new("");
    let c = with_help(Claude::new(none, none), |a| &mut a.0, CLAUDE_HELP, "claude");
    assert!(c.interactive(&strings(&["--model", "x", "hi"])));
    assert!(!c.interactive(&strings(&["-p", "hi"])));
    assert!(!c.interactive(&strings(&["mcp", "list"])));
    let g = with_help(Gemini::new(none, none), |a| &mut a.0, GEMINI_HELP, "gemini");
    assert!(!g.interactive(&strings(&["question"])));
    assert!(g.interactive(&strings(&["-m", "x"])));
    assert!(g
        .recorded_id(&strings(&["-r", "11111111-2222-3333-4444-555555555555"]))
        .is_some());
    assert!(g.recorded_id(&strings(&["-r", "latest"])).is_none());
    let x = with_help(Codex::new(none, none), |a| &mut a.0, CODEX_HELP, "codex");
    assert_eq!(
        x.recorded_id(&strings(&["resume", "OLD"])).as_deref(),
        Some("OLD")
    );
    assert!(x.interactive(&strings(&["resume", "OLD"])));
    assert!(!x.interactive(&strings(&["exec", "hi"])));
    let o = OpenCode::new(none, none);
    assert_eq!(
        o.recorded_id(&strings(&["--session=ses_1"])).as_deref(),
        Some("ses_1")
    );
    assert!(new("nope", Path::new("x"), Path::new("")).is_none());
    assert_eq!(names().len(), 17);
    assert!(names()
        .into_iter()
        .all(|n| new(n, Path::new("x"), Path::new("")).is_some()));
}

#[test]
fn interactive_rejects_one_shot_flags() {
    let c = with_help(claude(), |a| &mut a.0, "", "claude");
    for args in [
        &["-p", "hi"][..],
        &["--print=json"],
        &["--model", "x", "-v"],
        &["--version"],
        &["-V"],
        &["-h"],
        &["--help"],
    ] {
        assert!(!c.interactive(&strings(args)), "{args:?}");
    }
    for args in [
        &[][..],
        &["--model", "x", "hi"],
        &["--prompt", "x"],
        &["-c"],
    ] {
        assert!(c.interactive(&strings(args)), "{args:?}");
    }
    let c = with_help(claude(), |a| &mut a.0, CLAUDE_HELP, "claude");
    assert!(!c.interactive(&strings(&["--model", "x", "mcp"])));
    assert!(
        c.interactive(&strings(&["--model", "mcp"])),
        "a flag value is not a subcommand"
    );
    assert!(c.interactive(&strings(&["fix mcp"])));
}

/// The recorded session itself showing up as fresh (clock slack) is still this pod's.
#[test]
fn pick_recorded_that_is_fresh() {
    fn by(v: &String) -> &str {
        v
    }
    let none = |_: &String| None;
    let s = |t: &str| t.to_owned();
    let mut rec = pod(None);
    rec.recorded = Some("A".into());
    let plain = pod(None);
    assert_eq!(
        pick(vec![s("A")], Some(s("A")), &rec, by, none, "x").unwrap(),
        Some(s("A"))
    );
    assert!(matches!(
        pick(vec![s("B")], Some(s("A")), &rec, by, none, "x"),
        Err(FindError::Ambiguous(_))
    ));
    assert_eq!(
        pick(vec![s("B")], None, &plain, by, none, "x").unwrap(),
        Some(s("B"))
    );
    assert_eq!(
        pick(Vec::new(), Some(s("A")), &rec, by, none, "x").unwrap(),
        Some(s("A"))
    );
    assert_eq!(pick(Vec::new(), None, &plain, by, none, "x").unwrap(), None);
    assert!(matches!(
        pick(vec![s("B"), s("C")], None, &plain, by, none, "x"),
        Err(FindError::Ambiguous(_))
    ));
}

/// A session born after this pod started may be another pod's in the same folder: it is this
/// pod's only when every other pod there that started before it claims a different session.
#[test]
fn pick_refuses_a_session_another_pod_may_own() {
    fn by(v: &(String, SystemTime)) -> &str {
        &v.0
    }
    let born = |v: &(String, SystemTime)| Some(v.1);
    let t = now();
    let min = Duration::from_secs(60);
    let s = (String::from("S"), t);
    let rival = |id, started, sid: &str| Rival {
        id,
        started,
        sid: sid.to_owned(),
        frozen: false,
    };
    let frozen = |id, started, sid: &str| Rival {
        frozen: true,
        ..rival(id, started, sid)
    };
    let mut p = pod(None);
    p.rivals = vec![rival(7, t - min, "")];
    assert!(
        matches!(
            pick(vec![s.clone()], None, &p, by, born, "x"),
            Err(FindError::Ambiguous(_))
        ),
        "a pod with no session yet may own it"
    );
    p.rivals = vec![rival(7, t - min, "S")];
    assert!(
        matches!(
            pick(vec![s.clone()], None, &p, by, born, "x"),
            Err(FindError::Ambiguous(_))
        ),
        "a pod that claims it owns it"
    );
    // review r3 #2: a running pod's sid is only what its last check saw
    p.rivals = vec![rival(7, t - min, "R")];
    assert!(
        matches!(
            pick(vec![s.clone()], None, &p, by, born, "x"),
            Err(FindError::Ambiguous(_))
        ),
        "a running pod that last showed another session may have moved to it"
    );
    p.rivals = vec![frozen(7, t - min, "R"), rival(8, t + min, "")];
    assert_eq!(
        pick(vec![s.clone()], None, &p, by, born, "x").unwrap(),
        Some(s),
        "a frozen pod with another session, or a pod started after it, does not"
    );
}

/// A resume by position (`--last`, `latest`, `-c`) names no session: the pod cannot know it.
#[test]
fn pick_refuses_an_unnamed_resume() {
    let mut p = pod(None);
    p.unknown_resume = true;
    assert!(matches!(
        pick(
            Vec::<String>::new(),
            None,
            &p,
            String::as_str,
            |_| None,
            "x"
        ),
        Err(FindError::Ambiguous(_))
    ));
}

#[test]
fn unnamed_resumes_are_recognized() {
    const UUID: &str = "123e4567-e89b-12d3-a456-426614174000";
    // preset help: never run a real agent's --help or write its cache
    let mut codex = codex();
    codex.0.set_help(CODEX_HELP, "codex");
    let mut gemini = gemini();
    gemini.0.set_help(GEMINI_HELP, "gemini");
    assert!(codex.resumes_unnamed(&strings(&["resume", "--last"])));
    assert!(codex.resumes_unnamed(&strings(&["resume"])));
    assert!(!codex.resumes_unnamed(&strings(&["resume", "019a-id"])));
    assert!(!codex.resumes_unnamed(&strings(&[])));
    assert!(gemini.resumes_unnamed(&strings(&["--resume", "latest"])));
    assert!(gemini.resumes_unnamed(&strings(&["-r", "1"])));
    assert!(gemini.resumes_unnamed(&strings(&["--resume=latest"])));
    assert!(gemini.resumes_unnamed(&strings(&["--session-file", "x.json"])));
    assert!(gemini.resumes_unnamed(&strings(&["--resume=", UUID])));
    assert!(gemini.resumes_unnamed(&strings(&[
        "--resume",
        UUID,
        "--resume",
        "223e4567-e89b-12d3-a456-426614174000"
    ])));
    assert!(gemini.resumes_unnamed(&strings(&["--session-id", UUID, "--resume", "latest"])));
    assert!(gemini.resumes_unnamed(&strings(&["--resume", UUID, "--session-file", "x.json"])));
    assert!(!gemini.resumes_unnamed(&strings(&["--", "--resume", "latest"])));
    assert!(!gemini.resumes_unnamed(&strings(&["--resume", UUID])));
    assert!(!gemini.resumes_unnamed(&strings(&[])));
    let o = OpenCode::new(Path::new("opencode"), Path::new(""));
    assert!(o.resumes_unnamed(&strings(&["-c"])));
    assert!(o.resumes_unnamed(&strings(&["--continue"])));
    assert!(!o.resumes_unnamed(&strings(&["-s", "ses_1"])));
    assert!(
        !claude().resumes_unnamed(&strings(&["-c"])),
        "claude's id is exact"
    );
}

#[test]
fn home_uses_the_env_then_home() {
    let _env = env_lock();
    let (old_claude, old_home) = (
        std::env::var_os("CLAUDE_CONFIG_DIR"),
        std::env::var_os("HOME"),
    );
    std::env::set_var("CLAUDE_CONFIG_DIR", "/x/claude");
    let set = claude().home();
    std::env::set_var("CLAUDE_CONFIG_DIR", "");
    std::env::set_var("HOME", "/h");
    let fallback = claude().home();
    let none = OpenCode::new(Path::new("o"), Path::new("")).home();
    for (k, v) in [("CLAUDE_CONFIG_DIR", old_claude), ("HOME", old_home)] {
        match v {
            Some(v) => std::env::set_var(k, v),
            None => std::env::remove_var(k),
        }
    }
    assert_eq!(set, Some(PathBuf::from("/x/claude")));
    assert_eq!(fallback, Some(PathBuf::from("/h/.claude")));
    assert_eq!(none, None);
}

#[test]
fn clean_path_is_lexical() {
    for (from, want) in [
        ("/a/b/../c/./d", "/a/c/d"),
        ("/../a", "/a"),
        ("/a//b/", "/a/b"),
        ("a/../..", ".."),
        ("a/..", "."),
    ] {
        assert_eq!(clean_path(Path::new(from)), Path::new(want), "{from}");
    }
}

#[test]
fn recorded_id_of_empty_value_is_none() {
    let o = OpenCode::new(Path::new(""), Path::new(""));
    assert!(o.recorded_id(&strings(&["-s"])).is_none());
    assert_eq!(
        o.recorded_id(&strings(&["-s", "ses_2"])).as_deref(),
        Some("ses_2")
    );
}

// ---- explicit JSON null reads as the zero value, as in Go ----

#[test]
fn claude_null_fields_read_as_zero_values() {
    let home = TempDir::new();
    write(
        home.path().join("sessions/4.json"),
        r#"{"pid": 4, "sessionId": "s-n", "name": null, "status": null, "bridgeSessionId": null, "updatedAt": null}"#,
    );
    let info = find(
        &claude(),
        &PodView {
            rivals: Vec::new(),
            unknown_resume: false,
            child: 4,
            ..pod(Some(home.path()))
        },
    )
    .unwrap();
    assert!(info.sid == "s-n" && info.title.is_empty(), "{info:?}");
    assert!(!info.busy_known && !info.busy && !info.pinned, "{info:?}");
    assert!(info.empty && info.active.is_none(), "{info:?}");
}

#[test]
fn gemini_null_fields_read_as_zero_values() {
    let home = TempDir::new();
    let start = rfc3339(now() + Duration::from_secs(1));
    write(home.path().join("tmp/p/.project_root"), "/w");
    // kind null = main; startTime null = never new, but still usable as the recorded session
    write(
        home.path().join("tmp/p/chats/session-a.jsonl"),
        &format!("{{\"sessionId\": \"g-a\", \"startTime\": \"{start}\", \"kind\": null}}\n"),
    );
    write(
        home.path().join("tmp/p/chats/session-b.jsonl"),
        "{\"sessionId\": \"g-b\", \"startTime\": null, \"kind\": null}\n",
    );
    assert_eq!(find(&gemini(), &pod(Some(home.path()))).unwrap().sid, "g-a");
    let p = PodView {
        rivals: Vec::new(),
        unknown_resume: false,
        recorded: Some("g-b".to_owned()),
        ..pod(Some(home.path()))
    };
    assert!(
        matches!(gemini().find(&p), Err(FindError::Ambiguous(_))),
        "g-a is fresh and not g-b"
    );
}

#[test]
#[cfg(unix)]
fn opencode_null_fields_read_as_zero_values() {
    let _env = env_lock();
    let ms = now_ms();
    let dir = TempDir::new();
    let d = dir.path().to_str().unwrap();
    let bin = dir.path().join("opencode");
    let rows = format!(
        "[{{\"id\": \"ses_a\", \"title\": null, \"directory\": \"{d}\", \"created\": {}, \"updated\": null}}, \
          {{\"id\": \"ses_b\", \"title\": null, \"directory\": \"{d}\", \"created\": null, \"updated\": null}}]",
        ms + 500
    );
    write_exe(&bin, &format!("#!/bin/sh\ncat <<'X'\n{rows}\nX\n"));
    let mut a = OpenCode::new(&bin, Path::new(""));
    a.0.set_help(YARGS_HELP, "opencode");
    // ses_b has created null = 0: not new; ses_a has updated null = epoch
    let info = find(&a, &oc_pod(&dir)).unwrap();
    assert!(info.sid == "ses_a" && info.title.is_empty(), "{info:?}");
    assert_eq!(info.active, Some(UNIX_EPOCH));
}

#[test]
#[cfg(unix)]
fn opencode_that_closes_stdout_but_never_exits_is_killed_at_the_deadline() {
    let _env = env_lock();
    let dir = TempDir::new();
    let bin = dir.path().join("opencode");
    write_exe(&bin, "#!/bin/sh\nexec >&-\nsleep 60\n");
    let mut a = OpenCode::new(&bin, Path::new(""));
    a.0.set_help(YARGS_HELP, "opencode");
    a.1 = Duration::from_millis(300);
    let t = std::time::Instant::now();
    // the deadline refuses, and says why (it used to report no session at all)
    let got = a.find(&oc_pod(&dir));
    assert!(
        matches!(&got, Err(FindError::Store(why)) if why.contains("did not answer within")),
        "{got:?}"
    );
    assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
}
