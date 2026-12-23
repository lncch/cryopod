//! The v0.5.0 adapters (crush, copilot, cursor-agent, goose, droid, auggie, openhands), against
//! sample stores in temp dirs. No test runs a real agent: flag tables are built in or preset.

use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use rusqlite::Connection;
use serde_json::json;
use time::OffsetDateTime;

use super::super::auggie::{folder as auggie_folder, Auggie};
use super::super::copilot::Copilot;
use super::super::crush::Crush;
use super::super::cursor::Cursor;
use super::super::droid::{folder as droid_folder, Droid};
use super::super::goose::Goose;
use super::super::openhands::OpenHands;
use super::super::{is_uuid, names, new, new_uuid, rivals, Agent, FindError, Info, PodView, Rival};
use super::{now, pod, strings, write};
use crate::testutil::{env_lock, TempDir};

const MIN: Duration = Duration::from_secs(60);

fn ambiguous(r: &Result<Option<Info>, FindError>) -> bool {
    matches!(r, Err(FindError::Ambiguous(_)))
}

// ---- shared ----

#[test]
fn new_uuid_is_a_random_v4_uuid() {
    let (a, b) = (new_uuid().unwrap(), new_uuid().unwrap());
    assert!(is_uuid(&a) && is_uuid(&b), "{a} {b}");
    assert_ne!(a, b);
    assert_eq!(&a[14..15], "4", "{a}");
    assert!(matches!(&a[19..20], "8" | "9" | "a" | "b"), "{a}");
}

/// Only copilot presets a session id; every other agent starts with the user's own words.
#[test]
fn only_copilot_presets_a_session() {
    let args: Vec<String> = Vec::new();
    for n in names() {
        let a = new(
            n,
            Path::new("/nonexistent/bin"),
            Path::new("/nonexistent/state"),
        )
        .unwrap();
        assert_eq!(
            a.preset_session(&args).is_some(),
            n == "copilot",
            "{n} preset"
        );
    }
}

/// A crush or auggie pod keeps its sessions per project, not per folder: pods in two folders of
/// one project share a store, so each is the other's rival. A pod run with a flag that moves
/// its store or folder elsewhere counts in every folder.
#[test]
fn rivals_share_a_project_store() {
    let root = TempDir::new();
    let r = root.path().to_string_lossy().into_owned();
    for d in [
        "repo/.crush",
        "repo/.git",
        "repo/a/deep",
        "repo/b",
        "other/.crush",
    ] {
        fs::create_dir_all(root.path().join(d)).unwrap();
    }
    let pod = |id, agent: &str, cwd: &str, args: &[&str]| crate::state::Pod {
        id,
        agent: agent.into(),
        cwd: format!("{r}/{cwd}"),
        args: strings(args),
        started: Some(now().into()),
        ..crate::state::Pod::default()
    };
    let ids = |pods: &[crate::state::Pod], agent: &str, cwd: &str| -> Vec<i32> {
        rivals(pods, agent, &format!("{r}/{cwd}"), 1)
            .iter()
            .map(|x| x.id)
            .collect()
    };
    let crush = [
        pod(1, "crush", "repo/a/deep", &[]),
        pod(2, "crush", "repo/b", &[]),
        pod(3, "crush", "other", &[]),
        pod(4, "crush", "other", &["-D", "/x"]),
        pod(5, "crush", "other", &["--cwd=/y"]),
        pod(6, "goose", "repo/b", &[]),
    ];
    assert_eq!(ids(&crush, "crush", "repo/a/deep"), [2, 4, 5]);
    assert_eq!(ids(&crush, "crush", "other"), [3, 4, 5]);
    let auggie = [
        pod(1, "auggie", "repo/a", &[]),
        pod(2, "auggie", "repo/b", &[]),
        pod(3, "auggie", "other", &[]),
        pod(4, "auggie", "other", &["-w", "/x"]),
    ];
    assert_eq!(ids(&auggie, "auggie", "repo/a"), [2, 4]);
    let cursor = [
        pod(2, "cursor-agent", "repo/b", &[]),
        pod(3, "cursor-agent", "repo/a", &[]),
        pod(4, "cursor-agent", "other", &["--workspace", "/x"]),
        pod(5, "cursor-agent", "other", &["-w"]),
    ];
    assert_eq!(ids(&cursor, "cursor-agent", "repo/a"), [3, 4, 5]);
    // goose keeps one store but files each chat under its folder: the folder decides
    let goose = [
        pod(2, "goose", "repo/b", &[]),
        pod(3, "goose", "repo/a", &[]),
    ];
    assert_eq!(ids(&goose, "goose", "repo/a"), [3]);
}

// ---- goose ----

fn goose() -> Goose {
    Goose::new(Path::new(""), Path::new(""))
}

/// `(id, working_dir, created_at, session_type, parent, messages)`.
type GRow<'a> = (
    &'a str,
    &'a str,
    SystemTime,
    &'a str,
    Option<&'a str>,
    usize,
);

/// Goose writes `created_at` as SQLite's `CURRENT_TIMESTAMP`: UTC `YYYY-MM-DD HH:MM:SS`.
fn sql_time(t: SystemTime) -> String {
    let t = OffsetDateTime::from(t);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second()
    )
}

fn goose_db(home: &Path, rows: &[GRow<'_>]) {
    let dir = home.join("sessions");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("sessions.db");
    let _ = fs::remove_file(&path);
    let con = Connection::open(path).unwrap();
    con.execute_batch(
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, name TEXT NOT NULL DEFAULT '',
         session_type TEXT NOT NULL DEFAULT 'user', working_dir TEXT NOT NULL,
         created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP, updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
         recipe_json TEXT, parent_session_id TEXT, archived_at TIMESTAMP);
         CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, message_id TEXT,
         session_id TEXT NOT NULL, role TEXT NOT NULL, content_json TEXT NOT NULL,
         created_timestamp INTEGER NOT NULL);",
    )
    .unwrap();
    for (id, cwd, created, kind, parent, n) in rows {
        con.execute(
            "INSERT INTO sessions (id, name, session_type, working_dir, created_at, updated_at, parent_session_id) VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6)",
            rusqlite::params![id, format!("name {id}"), kind, cwd, sql_time(*created), parent],
        )
        .unwrap();
        for _ in 0..*n {
            con.execute(
                "INSERT INTO messages (session_id, role, content_json, created_timestamp) VALUES (?1, 'user', '[]', 0)",
                [id],
            )
            .unwrap();
        }
    }
}

#[test]
fn goose_args() {
    let g = goose();
    for args in [
        &[][..],
        &["session"],
        &["s"],
        &["session", "-r", "--session-id", "20261201_1"],
        &["session", "--name", "list"],
        &["session", "--with-builtin", "developer"],
    ] {
        assert!(g.interactive(&strings(args)), "{args:?}");
    }
    for args in [
        &["run", "-t", "hi"][..],
        &["session", "list"],
        &["session", "remove"],
        &["configure"],
        &["info"],
        &["-V"],
        &["--version"],
        &["session", "--help"],
    ] {
        assert!(!g.interactive(&strings(args)), "{args:?}");
    }
    for (args, want) in [
        (
            &["session", "-r", "--session-id", "20261201_1"][..],
            Some("20261201_1"),
        ),
        (
            &["session", "--resume", "--id=20261201_1"],
            Some("20261201_1"),
        ),
        (
            &["session", "--session-id", "20261201_1", "--resume"],
            Some("20261201_1"),
        ),
        (&["s", "-r", "--id", "20261201_1"], Some("20261201_1")),
        // --session-id without --resume: goose refuses to start
        (&["session", "--session-id", "20261201_1"], None),
        (&["session", "-r"], None),
        (&["session", "-r", "--name", "x"], None),
        (&["session", "-r", "--session-id", "a", "--id", "b"], None),
        // a fork copies the session into a new id
        (
            &["session", "-r", "--session-id", "20261201_1", "--fork"],
            None,
        ),
        (&["session", "-r", "--", "--session-id", "x"], None),
    ] {
        assert_eq!(g.recorded_id(&strings(args)).as_deref(), want, "{args:?}");
    }
    for (args, want) in [
        (&["session", "-r"][..], true),
        (&["session", "--resume"], true),
        (&["session", "-r", "--name", "x"], true),
        (&["session", "-r", "--path", "/x/y.jsonl"], true),
        (&["session", "-r", "--session-id"], true),
        (&["session", "-r", "--session-id", "a", "--id", "b"], true),
        (&["session", "-rn", "x"], true),
        (&["session", "--resume=true"], true),
        (&["session", "-r", "--session-id", "20261201_1"], false),
        (
            &["session", "-r", "--session-id", "20261201_1", "--fork"],
            false,
        ),
        (&["session", "--name", "x"], false),
        (&["session"], false),
        (&[], false),
    ] {
        assert_eq!(g.resumes_unnamed(&strings(args)), want, "{args:?}");
    }
}

/// Review r1 #6 for goose: a `--system` text starting with `- ` holds no flags.
#[test]
fn r1_06_goose_dash_text_is_a_value() {
    let g = goose();
    let args = strings(&[
        "session",
        "-r",
        "--session-id",
        "20261201_1",
        "--system",
        "- note: be brief",
    ]);
    assert_eq!(g.recorded_id(&args).as_deref(), Some("20261201_1"));
    assert!(!g.resumes_unnamed(&args));
}

#[test]
fn goose_finds_the_session_born_in_this_folder() {
    let home = TempDir::new();
    let late = now() + Duration::from_secs(3);
    goose_db(
        home.path(),
        &[
            ("20261201_1", "/w", now() - MIN, "user", None, 4),
            ("20261201_2", "/elsewhere", late, "user", None, 1),
            ("20261201_3", "/w", late, "user", None, 2),
            // sub-sessions and other kinds are never the pod's chat
            ("20261201_4", "/w", late, "sub_agent", Some("20261201_3"), 1),
            ("20261201_5", "/w", late, "hidden", None, 1),
            ("20261201_6", "/w", late, "scheduled", None, 1),
            ("20261201_7", "/w", late, "user", Some("20261201_3"), 1),
        ],
    );
    let got = goose().find(&pod(Some(home.path()))).unwrap().unwrap();
    assert_eq!(got.sid, "20261201_3");
    assert_eq!(got.title, "name 20261201_3");
    assert!(
        !got.empty && !got.busy_known && got.active.is_some(),
        "{got:?}"
    );
    // a session with no messages is empty: a thaw starts a new one
    goose_db(home.path(), &[("20261201_3", "/w", late, "user", None, 0)]);
    assert!(
        goose()
            .find(&pod(Some(home.path())))
            .unwrap()
            .unwrap()
            .empty
    );
}

#[test]
fn goose_refuses_to_guess() {
    let home = TempDir::new();
    let late = now() + Duration::from_secs(3);
    let g = goose();
    // no store: nothing
    assert!(g.find(&pod(Some(home.path()))).unwrap().is_none());
    // two fresh chats (a second goose, or /new inside this one): refuse
    goose_db(
        home.path(),
        &[
            ("20261201_3", "/w", late, "user", None, 1),
            ("20261201_4", "/w", late, "user", None, 1),
        ],
    );
    assert!(ambiguous(&g.find(&pod(Some(home.path())))));
    // a recorded session, then /new made another one: refuse
    goose_db(
        home.path(),
        &[
            ("20261201_1", "/w", now() - MIN, "user", None, 3),
            ("20261201_4", "/w", late, "user", None, 1),
        ],
    );
    let mut p = pod(Some(home.path()));
    p.recorded = Some("20261201_1".into());
    assert!(ambiguous(&g.find(&p)));
    // the recorded session alone is kept
    goose_db(
        home.path(),
        &[("20261201_1", "/w", now() - MIN, "user", None, 3)],
    );
    assert_eq!(g.find(&p).unwrap().unwrap().sid, "20261201_1");
    // a bare --resume took the global newest session: refuse
    let mut p = pod(Some(home.path()));
    p.unknown_resume = true;
    assert!(ambiguous(&g.find(&p)));
    // another goose pod here started before the chat was born: it may be its chat
    goose_db(home.path(), &[("20261201_3", "/w", late, "user", None, 1)]);
    let mut p = pod(Some(home.path()));
    p.rivals = vec![Rival {
        id: 77,
        started: now(),
        sid: String::new(),
        frozen: false,
    }];
    assert!(ambiguous(&g.find(&p)));
    // a store that is not a database refuses
    write(home.path().join("sessions/sessions.db"), "not sqlite");
    assert!(g.find(&pod(Some(home.path()))).is_err());
}

/// Review r1 #2: a rival pod owns a session born in its own start second. Goose writes
/// `created_at` in whole seconds, so a session born 0.3 s after the rival started reads as
/// born before it; the rival's own slack must apply.
#[test]
fn r1_02_a_rival_owns_a_session_from_its_start_second() {
    let home = TempDir::new();
    let secs = now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let base = std::time::UNIX_EPOCH + Duration::from_secs(secs);
    goose_db(home.path(), &[("20261201_3", "/w", base, "user", None, 1)]);
    let mut p = pod(Some(home.path()));
    p.started = base - Duration::from_secs(10);
    p.rivals = vec![Rival {
        id: 9,
        started: base + Duration::from_millis(500),
        sid: String::new(),
        frozen: false,
    }];
    assert!(ambiguous(&goose().find(&p)), "took the rival's session");
}

#[test]
#[cfg(unix)]
fn goose_home_follows_its_env() {
    let _lock = env_lock();
    let old = ["GOOSE_PATH_ROOT", "XDG_DATA_HOME", "HOME"].map(|k| (k, env::var_os(k)));
    env::set_var("HOME", "/h");
    env::remove_var("GOOSE_PATH_ROOT");
    env::remove_var("XDG_DATA_HOME");
    assert_eq!(goose().home(), Some(PathBuf::from("/h/.local/share/goose")));
    env::set_var("XDG_DATA_HOME", "relative");
    assert_eq!(goose().home(), Some(PathBuf::from("/h/.local/share/goose")));
    env::set_var("XDG_DATA_HOME", "/x");
    assert_eq!(goose().home(), Some(PathBuf::from("/x/goose")));
    env::set_var("GOOSE_PATH_ROOT", "/g");
    assert_eq!(goose().home(), Some(PathBuf::from("/g/data")));
    for (k, v) in old {
        match v {
            Some(v) => env::set_var(k, v),
            None => env::remove_var(k),
        }
    }
}

#[test]
fn goose_resume_argv() {
    let g = goose();
    let full = Info {
        sid: "20261201_3".into(),
        ..Info::default()
    };
    for (args, want) in [
        (&[][..], "goose session --resume --session-id 20261201_3"),
        (
            &["s", "--with-builtin", "developer", "--debug"],
            "goose session --with-builtin developer --debug --resume --session-id 20261201_3",
        ),
        (
            &["session", "-r", "--id", "20261201_1", "--max-turns", "5"],
            "goose session --max-turns 5 --resume --session-id 20261201_3",
        ),
        (
            &["session", "-n", "my chat", "--model", "m", "--fork"],
            "goose session --model m --resume --session-id 20261201_3",
        ),
        (
            &["session", "-rn", "x", "--history", "--edit"],
            "goose session --resume --session-id 20261201_3",
        ),
        (
            &["session", "--path", "/p/s.jsonl", "--", "--model"],
            "goose session --resume --session-id 20261201_3",
        ),
    ] {
        assert_eq!(
            g.resume_argv("goose", &strings(args), &full).join(" "),
            want,
            "{args:?}"
        );
    }
    let empty = Info {
        empty: true,
        ..full
    };
    assert_eq!(
        g.resume_argv("goose", &strings(&["session", "--debug"]), &empty)
            .join(" "),
        "goose session --debug"
    );
}

// ---- crush ----

fn crush() -> Crush {
    Crush::new(Path::new(""), Path::new(""))
}

/// The tests' "now" in whole seconds, as crush's `strftime('%s','now')` writes it.
fn now_unix() -> i64 {
    i64::try_from(
        now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap()
}

/// `(id, parent, created_at, updated_at, message_count)`, times in seconds from now.
type CRow<'a> = (&'a str, Option<&'a str>, i64, i64, i64);

/// A project folder `<tmp>/proj` with `.crush/crush.db` holding `rows`; returns its path.
fn crush_db(root: &TempDir, rows: &[CRow<'_>]) -> String {
    let proj = root.path().join("proj");
    fs::create_dir_all(proj.join(".crush")).unwrap();
    let path = proj.join(".crush/crush.db");
    let _ = fs::remove_file(&path);
    let con = Connection::open(path).unwrap();
    con.execute_batch(
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, parent_session_id TEXT, title TEXT NOT NULL,
         message_count INTEGER NOT NULL DEFAULT 0, prompt_tokens INTEGER, completion_tokens INTEGER,
         cost REAL, updated_at INTEGER NOT NULL, created_at INTEGER NOT NULL)",
    )
    .unwrap();
    for (id, parent, created, updated, n) in rows {
        con.execute(
            "INSERT INTO sessions (id, parent_session_id, title, message_count, updated_at, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![id, parent, format!("title {id}"), n, now_unix() + updated, now_unix() + created],
        )
        .unwrap();
    }
    proj.to_string_lossy().into_owned()
}

fn crush_pod(cwd: &str) -> PodView {
    PodView {
        cwd: cwd.to_owned(),
        ..pod(None)
    }
}

const U1: &str = "11111111-1111-4111-8111-111111111111";
const U2: &str = "22222222-2222-4222-8222-222222222222";
const U3: &str = "33333333-3333-4333-8333-333333333333";

#[test]
fn crush_args() {
    let c = crush();
    for args in [
        &[][..],
        &["-y"],
        &["-yy", "-d"],
        &["-s", U1],
        &["-C"],
        &["--host", "unix:///s"],
    ] {
        assert!(c.interactive(&strings(args)), "{args:?}");
    }
    for args in [
        &["run", "hi"][..],
        &["fix the bug"],
        &["session", "list"],
        &["logs"],
        &["-v"],
        &["--version"],
        &["-h"],
    ] {
        assert!(!c.interactive(&strings(args)), "{args:?}");
    }
    for (args, want) in [
        (&["-s", U1][..], Some(U1)),
        (&["--session", U1], Some(U1)),
        (
            &["--session=11111111-1111-4111-8111-111111111111"],
            Some(U1),
        ),
        (&["-y", "-s", U1, "-d"], Some(U1)),
        // a hash prefix (as crush's exit banner prints) names a session only by lookup
        (&["-s", "a1b2c3d"], None),
        (&["-s"], None),
        (&["-C"], None),
        (&["-s", U1, "-s", U2], None),
        (&["-ys", U1], None),
        (&["--", "-s", U1], None),
    ] {
        assert_eq!(c.recorded_id(&strings(args)).as_deref(), want, "{args:?}");
    }
    for (args, want) in [
        (&["-C"][..], true),
        (&["--continue"], true),
        (&["-yC"], true),
        (&["-s", "a1b2c3d"], true),
        (&["-s"], true),
        (&["-s", U1, "--session", U2], true),
        (&["-ys", U1], true),
        (&["-s", U1], false),
        (&["-y"], false),
        (&[], false),
    ] {
        assert_eq!(c.resumes_unnamed(&strings(args)), want, "{args:?}");
    }
}

#[test]
fn crush_finds_the_new_session_in_its_project() {
    let root = TempDir::new();
    let proj = crush_db(
        &root,
        &[
            (U1, None, -60, -50, 4),
            (U2, None, 3, 9, 2),
            // a sub-agent's session has a parent: never the pod's chat
            ("msg$$call", Some(U2), 4, 5, 3),
        ],
    );
    let got = crush().find(&crush_pod(&proj)).unwrap().unwrap();
    assert_eq!(
        (got.sid.as_str(), got.title.as_str()),
        (U2, "title 22222222-2222-4222-8222-222222222222")
    );
    assert!(
        !got.empty && !got.busy_known && got.active.is_some(),
        "{got:?}"
    );
    // from a folder inside the project, the project's .crush holds the session
    let deep = format!("{proj}/src/deep");
    fs::create_dir_all(&deep).unwrap();
    assert_eq!(crush().find(&crush_pod(&deep)).unwrap().unwrap().sid, U2);
    // a row with no messages is empty
    let proj = crush_db(&root, &[(U2, None, 3, 3, 0)]);
    assert!(crush().find(&crush_pod(&proj)).unwrap().unwrap().empty);
    // the recorded session, resumed
    let proj = crush_db(&root, &[(U1, None, -60, 5, 4)]);
    let mut p = crush_pod(&proj);
    p.recorded = Some(U1.into());
    assert_eq!(crush().find(&p).unwrap().unwrap().sid, U1);
}

/// `--clean` keeps its chat in a temporary dir that crush deletes on exit, so a session in the
/// project's store is another run's.
#[test]
fn crush_clean_is_never_found() {
    let root = TempDir::new();
    let proj = crush_db(&root, &[(U2, None, 3, 9, 2)]);
    let mut p = crush_pod(&proj);
    p.args = vec!["--clean".into()];
    assert!(crush().find(&p).unwrap().is_none());
}

#[test]
fn crush_refuses_to_guess() {
    let root = TempDir::new();
    let c = crush();
    // no .crush anywhere up from the folder: nothing
    let bare = root.path().join("bare");
    fs::create_dir_all(&bare).unwrap();
    assert!(c
        .find(&crush_pod(&bare.to_string_lossy()))
        .unwrap()
        .is_none());
    // no session yet (crush writes the row on the first prompt): nothing
    let proj = crush_db(&root, &[(U1, None, -60, -50, 4)]);
    assert!(c.find(&crush_pod(&proj)).unwrap().is_none());
    // two new sessions (a /new, or another crush in the project): refuse
    let proj = crush_db(&root, &[(U2, None, 3, 3, 1), (U3, None, 4, 4, 1)]);
    assert!(ambiguous(&c.find(&crush_pod(&proj))));
    // an older session was used since the pod started (a switch in the TUI): refuse
    let proj = crush_db(&root, &[(U1, None, -60, 6, 4), (U2, None, 3, 3, 1)]);
    assert!(ambiguous(&c.find(&crush_pod(&proj))));
    // a recorded pod, and a new session appeared: refuse
    let proj = crush_db(&root, &[(U1, None, -60, -50, 4), (U2, None, 3, 3, 1)]);
    let mut p = crush_pod(&proj);
    p.recorded = Some(U1.into());
    assert!(ambiguous(&c.find(&p)));
    // -C took the most recent session: refuse
    let mut p = crush_pod(&proj);
    p.unknown_resume = true;
    assert!(ambiguous(&c.find(&p)));
    // another crush pod in the project started first: it may own the session
    let proj = crush_db(&root, &[(U2, None, 3, 3, 1)]);
    let mut p = crush_pod(&proj);
    p.rivals = vec![Rival {
        id: 9,
        started: now(),
        sid: String::new(),
        frozen: false,
    }];
    assert!(ambiguous(&c.find(&p)));
    // a data dir or folder flag moves the store where cryopod does not look: nothing
    for args in [
        &["-D", "/x"][..],
        &["--data-dir=/x"],
        &["-c", "/y"],
        &["--cwd", "/y"],
    ] {
        let mut p = crush_pod(&proj);
        p.args = strings(args);
        assert!(c.find(&p).unwrap().is_none(), "{args:?}");
    }
    // a store that is not a database refuses
    write(format!("{proj}/.crush/crush.db"), "not sqlite");
    assert!(c.find(&crush_pod(&proj)).is_err());
}

/// Crush writes a session on the first prompt: a new session in the project from before
/// anyone typed into the pod is another run's (`crush run` in a script), never the pod's.
#[test]
fn crush_needs_a_key_typed_before_the_session() {
    let root = TempDir::new();
    let proj = crush_db(&root, &[(U2, None, 3, 3, 1)]);
    let mut p = crush_pod(&proj);
    p.prompt_since = None;
    assert!(ambiguous(&crush().find(&p)), "nothing typed yet");
    p.prompt_since = Some(now() + MIN);
    assert!(
        crush().find(&p).unwrap().is_none(),
        "born before the first key"
    );
    p.prompt_since = Some(now());
    assert_eq!(crush().find(&p).unwrap().unwrap().sid, U2);
    // a recorded session needs no key
    let proj = crush_db(&root, &[(U1, None, -60, -50, 4)]);
    let mut p = crush_pod(&proj);
    p.prompt_since = None;
    p.recorded = Some(U1.into());
    assert_eq!(crush().find(&p).unwrap().unwrap().sid, U1);
}

/// Review r1 #3: with no first key known (an adopted pane), a new session is not dropped:
/// it may be the one the pane switched to, so the recorded one is not taken either.
#[test]
fn r1_03_crush_unknown_typing_or_a_switch_refuses() {
    let root = TempDir::new();
    let proj = crush_db(&root, &[(U1, None, -600, -500, 4), (U2, None, 3, 3, 1)]);
    let mut p = crush_pod(&proj);
    p.prompt_since = None;
    p.recorded = Some(U1.into());
    assert!(
        ambiguous(&crush().find(&p)),
        "fell back to the recorded session"
    );
    p.recorded = None;
    assert!(ambiguous(&crush().find(&p)), "no key known: refuse");
    // born after the start but before the first key, then written after it: a switch to it
    let proj = crush_db(&root, &[(U1, None, -60, -10, 2), (U2, None, -5, -5, 1)]);
    let mut p = crush_pod(&proj);
    p.started = now() - Duration::from_secs(100);
    p.prompt_since = Some(now() - Duration::from_secs(40));
    assert!(ambiguous(&crush().find(&p)), "missed the switch");
    // the same session left alone since the key is another run's: the pod's is taken
    let proj = crush_db(&root, &[(U1, None, -60, -50, 2), (U2, None, -5, -5, 1)]);
    let mut p = crush_pod(&proj);
    p.started = now() - Duration::from_secs(100);
    p.prompt_since = Some(now() - Duration::from_secs(40));
    assert_eq!(crush().find(&p).unwrap().unwrap().sid, U2);
}

/// Review r2 #1: an attached value with a space (`-rmy chat`, `-D/Users/me/My Drive`) still
/// holds its flag: an unnamed resume or a moved store is not missed (wave 1 too).
#[test]
fn r2_01_attached_values_with_spaces_still_count() {
    let none = Path::new("");
    let kimi = super::super::kimi::Kimi::new(none, none);
    assert!(kimi.resumes_unnamed(&strings(&["-Smy session"])));
    let hermes = super::super::hermes::Hermes::new(none, none);
    assert!(hermes.resumes_unnamed(&strings(&["-cmy chat"])));
    let grok = super::super::grok::Grok::new(none, none);
    assert!(grok.resumes_unnamed(&strings(&["-rmy title"])));
    assert!(droid().resumes_unnamed(&strings(&["-rmy title"])));
    assert_eq!(copilot().preset_session(&strings(&["-rmy chat"])), None);
    let root = TempDir::new();
    let proj = crush_db(&root, &[(U2, None, 3, 3, 1)]);
    for args in [&["-D/Users/me/My Drive"][..], &["-c/Users/me/My Project"]] {
        let mut p = crush_pod(&proj);
        p.args = strings(args);
        assert!(crush().find(&p).unwrap().is_none(), "{args:?}");
    }
    // a prompt that starts with "- " is still a value
    assert!(copilot()
        .preset_session(&strings(&["-i", "- run the tests"]))
        .is_some());
}

/// Review r2 #5: the "older session used" bound is the same instant as the "born since the
/// start" bound, so a session born in the sub-second gap between them is not missed.
#[test]
fn r2_05_crush_one_bound_for_old_and_new() {
    let root = TempDir::new();
    // created at the whole second just before the bound, used since the start
    let proj = crush_db(&root, &[(U1, None, -600, -500, 4), (U2, None, 0, 50, 2)]);
    let mut p = crush_pod(&proj);
    let whole = std::time::UNIX_EPOCH + Duration::from_secs(u64::try_from(now_unix()).unwrap());
    p.started = whole + Duration::from_millis(2500);
    p.recorded = Some(U1.into());
    assert!(
        ambiguous(&crush().find(&p)),
        "missed a session born in the gap"
    );
}

/// Review r3 #2: a running rival's pod file shows only what its last check saw, so its sid
/// does not excuse it: it may have moved to the new session since. A frozen rival's sid is
/// fixed, so a frozen pod with another session is no owner.
#[test]
fn r3_02_only_a_frozen_rivals_session_is_trusted() {
    let root = TempDir::new();
    let proj = crush_db(&root, &[(U1, None, -600, -500, 4), (U2, None, 3, 3, 1)]);
    let rival = |state: &str| crate::state::Pod {
        id: 9,
        agent: "crush".into(),
        cwd: proj.clone(),
        state: state.into(),
        sid: U1.into(),
        started: Some(now().into()),
        ..crate::state::Pod::default()
    };
    let mut p = crush_pod(&proj);
    p.rivals = rivals(&[rival("awake")], "crush", &proj, 1);
    assert!(
        ambiguous(&crush().find(&p)),
        "trusted a running rival's old sid"
    );
    p.rivals = rivals(&[rival("frozen")], "crush", &proj, 1);
    assert_eq!(crush().find(&p).unwrap().unwrap().sid, U2);
}

/// Review r5 #1/#2: cryopod cannot tell from the process table that a pid is not a pod (a pod
/// shows its agent's name, and its binary may be a renamed copy), so a pod file whose pid is
/// now another process still counts as a rival: refusing is the safe side (README limits).
#[test]
#[cfg(unix)]
fn r5_01_a_stale_pod_file_still_counts_as_a_rival() {
    let mut sleep = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let pid = i32::try_from(sleep.id()).unwrap();
    let stale = crate::state::Pod {
        id: pid,
        agent: "crush".into(),
        cwd: "/w".into(),
        state: "awake".into(),
        started: Some((now() - MIN * 60).into()),
        ..crate::state::Pod::default()
    };
    let got = rivals(&[stale], "crush", "/w", 1);
    let _ = sleep.kill();
    let _ = sleep.wait();
    assert_eq!(got.len(), 1, "a pod file was dropped on a guess: {got:?}");
}

#[test]
fn crush_resume_argv() {
    let c = crush();
    let full = Info {
        sid: U2.into(),
        ..Info::default()
    };
    for (args, want) in [
        (&[][..], format!("crush -s {U2}")),
        (&["-y", "-d"], format!("crush -y -d -s {U2}")),
        (&["-yy", "-C"], format!("crush -yy -s {U2}")),
        (
            &["--session", U1, "--prompt", "a=b"],
            format!("crush --prompt a=b -s {U2}"),
        ),
        (
            &["-s=a1b2", "-H", "unix:///s"],
            format!("crush -H unix:///s -s {U2}"),
        ),
        (&["-ys", U1], format!("crush -s {U2}")),
        (&["-d", "--", "-s"], format!("crush -d -s {U2}")),
    ] {
        assert_eq!(
            c.resume_argv("crush", &strings(args), &full).join(" "),
            want,
            "{args:?}"
        );
    }
    let empty = Info {
        empty: true,
        ..full
    };
    assert_eq!(
        c.resume_argv("crush", &strings(&["-y", "-C"]), &empty)
            .join(" "),
        "crush -y"
    );
}

// ---- cursor-agent ----

fn cursor() -> Cursor {
    Cursor::new(Path::new(""), Path::new(""))
}

/// One chat folder under `<home>/chats/<md5(cwd)>/<id>`: its `meta.json` sidecar (written at
/// start) and, when `blobs` is `Some`, a `store.db` with that many blobs.
fn cursor_chat(home: &Path, cwd: &str, id: &str, meta: &serde_json::Value, blobs: Option<usize>) {
    let dir = home
        .join("chats")
        .join(super::super::md5::hex(cwd.as_bytes()))
        .join(id);
    fs::create_dir_all(&dir).unwrap();
    write(dir.join("meta.json"), &meta.to_string());
    let db = dir.join("store.db");
    let _ = fs::remove_file(&db);
    if let Some(n) = blobs {
        let con = Connection::open(db).unwrap();
        con.execute_batch(
            "CREATE TABLE blobs (id TEXT PRIMARY KEY, data BLOB);
             CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);",
        )
        .unwrap();
        for i in 0..n {
            con.execute("INSERT INTO blobs VALUES (?1, x'00')", [i.to_string()])
                .unwrap();
        }
    }
}

/// A sidecar born `born` ms from now, last updated `updated` ms from now.
fn cursor_meta(born: i64, updated: i64) -> serde_json::Value {
    let t = super::now_ms();
    json!({"schemaVersion": 1, "createdAtMs": t + born, "updatedAtMs": t + updated,
           "hasConversation": true, "title": "fix the bug", "cwd": "/w"})
}

/// The same sidecar for a chat with no conversation yet.
fn cursor_meta_new(born: i64, updated: i64) -> serde_json::Value {
    let mut m = cursor_meta(born, updated);
    m["hasConversation"] = json!(false);
    m
}

#[test]
fn cursor_args() {
    let c = cursor();
    for args in [
        &[][..],
        &["fix the bug"],
        &["agent", "fix it"],
        &["opus"],
        &["--resume", U1],
        &["--resume=11111111-1111-4111-8111-111111111111"],
        &["ls"],
        &["resume"],
        &["--model", "gpt-5", "-f"],
    ] {
        assert!(c.interactive(&strings(args)), "{args:?}");
    }
    for args in [
        &["-p", "hi"][..],
        &["--print"],
        &["--list-models"],
        &["login"],
        &["status"],
        &["mcp", "list"],
        &["persist"],
        &["create-chat"],
        &["-v"],
        &["-h"],
    ] {
        assert!(!c.interactive(&strings(args)), "{args:?}");
    }
    for (args, want) in [
        (&["--resume", U1][..], Some(U1)),
        (&["--resume=11111111-1111-4111-8111-111111111111"], Some(U1)),
        (&["agent", "--resume", U1, "-f"], Some(U1)),
        (&["--new-session-id", U1], Some(U1)),
        (&["--resume", "-1"], None),
        (&["--resume", "fix it"], None),
        (&["--resume"], None),
        (&["--continue"], None),
        (&["--resume", U1, "--continue"], None),
        (&["ls"], None),
        (&["--resume", U1, "--resume", U2], None),
    ] {
        assert_eq!(c.recorded_id(&strings(args)).as_deref(), want, "{args:?}");
    }
    for (args, want) in [
        (&["--resume"][..], true),
        (&["--resume", "-f"], true),
        (&["--resume=-2"], true),
        (&["--resume", "fix it"], true),
        (&["--continue"], true),
        (&["ls"], true),
        (&["resume"], true),
        (&["--resume", U1, "--resume", U2], true),
        (&["--resume", U1], false),
        (&["--new-session-id", U1], false),
        (&["fix the bug"], false),
        (&[], false),
    ] {
        assert_eq!(c.resumes_unnamed(&strings(args)), want, "{args:?}");
    }
}

/// Review r1 #5 and #6 for cursor-agent: `ls`/`resume` after `--` and `- ` prompts are text.
#[test]
fn r1_05_06_cursor_prompt_words() {
    let c = cursor();
    for args in [
        &["--", "ls"][..],
        &["--", "resume"],
        &["- write tests"],
        &["-f", "- write tests"],
    ] {
        assert!(!c.resumes_unnamed(&strings(args)), "{args:?}");
    }
    assert_eq!(
        c.recorded_id(&strings(&["--resume", U1, "- go on"]))
            .as_deref(),
        Some(U1)
    );
}

#[test]
fn cursor_finds_the_chat_born_in_this_folder() {
    let home = TempDir::new();
    let h = home.path();
    cursor_chat(h, "/w", U1, &cursor_meta(-60_000, -50_000), Some(3));
    cursor_chat(h, "/w", U2, &cursor_meta(3000, 9000), Some(5));
    // a sub-agent's chat sits in the same folder, marked in its sidecar
    let mut sub = cursor_meta(4000, 5000);
    sub["isSubagent"] = json!(true);
    cursor_chat(h, "/w", U3, &sub, Some(1));
    // another folder's chats are in another bucket
    cursor_chat(
        h,
        "/elsewhere",
        "44444444-4444-4444-8444-444444444444",
        &cursor_meta(3000, 3000),
        Some(1),
    );
    let got = cursor().find(&pod(Some(h))).unwrap().unwrap();
    assert_eq!((got.sid.as_str(), got.title.as_str()), (U2, "fix the bug"));
    assert!(
        !got.empty && !got.busy_known && got.active.is_some(),
        "{got:?}"
    );
    // a chat with no conversation and no store yet is empty
    let home = TempDir::new();
    cursor_chat(home.path(), "/w", U2, &cursor_meta_new(3000, 3000), None);
    assert!(
        cursor()
            .find(&pod(Some(home.path())))
            .unwrap()
            .unwrap()
            .empty
    );
    // the recorded chat, resumed
    let home = TempDir::new();
    cursor_chat(
        home.path(),
        "/w",
        U1,
        &cursor_meta(-60_000, -50_000),
        Some(3),
    );
    let mut p = pod(Some(home.path()));
    p.recorded = Some(U1.into());
    assert_eq!(cursor().find(&p).unwrap().unwrap().sid, U1);
}

#[test]
fn cursor_refuses_to_guess() {
    let c = cursor();
    let home = TempDir::new();
    let h = home.path();
    // no chats folder: nothing
    assert!(c.find(&pod(Some(h))).unwrap().is_none());
    // a sidecar that says there is a conversation, but no store: refuse, never "empty"
    cursor_chat(h, "/w", U2, &cursor_meta(3000, 3000), None);
    assert!(c.find(&pod(Some(h))).unwrap().is_none());
    // "no conversation" while the store holds blobs: the sidecar is behind, refuse
    cursor_chat(h, "/w", U2, &cursor_meta_new(3000, 3000), Some(2));
    assert!(c.find(&pod(Some(h))).unwrap().is_none());
    // a broken sidecar on a chat folder: cryopod cannot tell when it was born, refuse
    cursor_chat(h, "/w", U2, &cursor_meta(3000, 3000), Some(2));
    write(
        h.join("chats")
            .join(super::super::md5::hex(b"/w"))
            .join(U3)
            .join("meta.json"),
        "{",
    );
    assert!(ambiguous(&c.find(&pod(Some(h)))));
    // two new chats (a /new, or another cursor-agent here): refuse
    cursor_chat(h, "/w", U3, &cursor_meta(4000, 4000), Some(1));
    assert!(ambiguous(&c.find(&pod(Some(h)))));
    // an older chat was used since the pod started (/resume in the TUI): refuse
    let home = TempDir::new();
    let h = home.path();
    cursor_chat(h, "/w", U1, &cursor_meta(-60_000, 6000), Some(3));
    cursor_chat(h, "/w", U2, &cursor_meta(3000, 3000), Some(1));
    assert!(ambiguous(&c.find(&pod(Some(h)))));
    // a recorded pod and a new chat: refuse
    cursor_chat(h, "/w", U1, &cursor_meta(-60_000, -50_000), Some(3));
    let mut p = pod(Some(h));
    p.recorded = Some(U1.into());
    assert!(ambiguous(&c.find(&p)));
    // --continue took the latest chat: refuse
    let mut p = pod(Some(h));
    p.unknown_resume = true;
    assert!(ambiguous(&c.find(&p)));
    // a rival pod here started first
    let home = TempDir::new();
    cursor_chat(home.path(), "/w", U2, &cursor_meta(3000, 3000), Some(1));
    let mut p = pod(Some(home.path()));
    p.rivals = vec![Rival {
        id: 9,
        started: now(),
        sid: String::new(),
        frozen: false,
    }];
    assert!(ambiguous(&c.find(&p)));
    // --workspace and --worktree move the chat to another folder's bucket: nothing
    for args in [&["--workspace", "/x"][..], &["-w"], &["--worktree=fix"]] {
        let mut p = pod(Some(home.path()));
        p.args = strings(args);
        assert!(c.find(&p).unwrap().is_none(), "{args:?}");
    }
    // a store that is not a database refuses
    let dir = home
        .path()
        .join("chats")
        .join(super::super::md5::hex(b"/w"))
        .join(U2);
    write(dir.join("store.db"), "not sqlite");
    assert!(c.find(&pod(Some(home.path()))).is_err());
}

#[test]
fn cursor_home_follows_its_env() {
    let _lock = env_lock();
    let old = ["CURSOR_CONFIG_DIR", "XDG_CONFIG_HOME", "HOME"].map(|k| (k, env::var_os(k)));
    env::set_var("HOME", "/h");
    env::remove_var("CURSOR_CONFIG_DIR");
    env::set_var("XDG_CONFIG_HOME", "  ");
    assert_eq!(cursor().home(), Some(PathBuf::from("/h/.cursor")));
    env::set_var("XDG_CONFIG_HOME", "/x");
    assert_eq!(cursor().home(), Some(PathBuf::from("/x/cursor")));
    env::set_var("CURSOR_CONFIG_DIR", "/c");
    assert_eq!(cursor().home(), Some(PathBuf::from("/c")));
    for (k, v) in old {
        match v {
            Some(v) => env::set_var(k, v),
            None => env::remove_var(k),
        }
    }
}

#[test]
fn cursor_resume_argv() {
    let c = cursor();
    let full = Info {
        sid: U2.into(),
        ..Info::default()
    };
    for (args, want) in [
        (&[][..], format!("cursor-agent --resume {U2}")),
        (
            &["fix the bug", "-f"],
            format!("cursor-agent -f --resume {U2}"),
        ),
        (
            &["--resume", U1, "--model", "gpt-5"],
            format!("cursor-agent --model gpt-5 --resume {U2}"),
        ),
        (
            &["--resume", "fix it"],
            format!("cursor-agent --resume {U2}"),
        ),
        (
            &["--continue", "--add-dir", "/d"],
            format!("cursor-agent --add-dir /d --resume {U2}"),
        ),
        (
            &["agent", "--new-session-id", U1, "--sandbox", "enabled"],
            format!("cursor-agent --sandbox enabled --resume {U2}"),
        ),
        (
            &["--yolo", "--", "--model"],
            format!("cursor-agent --yolo --resume {U2}"),
        ),
    ] {
        assert_eq!(
            c.resume_argv("cursor-agent", &strings(args), &full)
                .join(" "),
            want,
            "{args:?}"
        );
    }
    let empty = Info {
        empty: true,
        ..full
    };
    assert_eq!(
        c.resume_argv("cursor-agent", &strings(&["-f", "hi"]), &empty)
            .join(" "),
        "cursor-agent -f"
    );
}

// ---- openhands ----

fn openhands() -> OpenHands {
    OpenHands::new(Path::new(""), Path::new(""))
}

const H1: &str = "11111111111141118111111111111111";
const H2: &str = "22222222222242228222222222222222";
const H3: &str = "33333333333343338333333333333333";

fn set_mtime(path: &Path, t: SystemTime) {
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(t)
        .unwrap();
}

/// `<home>/<hex>/base_state.json` (last written at `updated`) and one event file written at
/// `born` (`None`: no events yet).
fn oh_conv(
    home: &Path,
    hex: &str,
    cwd: &str,
    status: &str,
    born: Option<SystemTime>,
    updated: SystemTime,
) {
    let dir = home.join(hex);
    let base = dir.join("base_state.json");
    write(
        &base,
        &json!({"id": hex, "workspace": {"working_dir": cwd, "kind": "LocalWorkspace"},
                "execution_status": status, "persistence_dir": dir.to_string_lossy()})
        .to_string(),
    );
    set_mtime(&base, updated);
    fs::create_dir_all(dir.join("events")).unwrap();
    if let Some(born) = born {
        let ev = dir.join("events/event-00000-0df665dd-1111-4111-8111-111111111111.json");
        write(
            &ev,
            r#"{"kind":"SystemPromptEvent","timestamp":"2026-12-01T03:56:17.804677"}"#,
        );
        set_mtime(&ev, born);
    }
}

#[test]
fn openhands_args() {
    let o = openhands();
    for args in [
        &[][..],
        &["--resume", H1],
        &["--resume", "11111111-1111-4111-8111-111111111111"],
        &["--resume", "--last"],
        // a task without --headless opens the TUI with it queued
        &["-t", "fix the bug"],
        &["-f", "task.md", "--always-approve"],
    ] {
        assert!(o.interactive(&strings(args)), "{args:?}");
    }
    for args in [
        &["--headless", "-t", "hi"][..],
        // a bare --resume lists conversations and exits
        &["--resume"],
        &["--resume", "--yolo"],
        &["--last"],
        &["serve"],
        &["view", H1],
        &["mcp", "list"],
        &["--version"],
        &["-v"],
        &["-h"],
        // argparse takes abbreviations (`--tas` is --task, `--head` is --headless), which
        // cryopod's flag table cannot read: such a run is passed through, never frozen
        &["--tas", "fix bug"],
        &["--head", "-t", "x"],
        &["--res", "abc"],
    ] {
        assert!(!o.interactive(&strings(args)), "{args:?}");
    }
    for (args, want) in [
        (&["--resume", H1][..], Some(H1)),
        (&["--resume=11111111-1111-4111-8111-111111111111"], Some(H1)),
        (
            &["--resume", "11111111111141118111111111111111", "--yolo"],
            Some(H1),
        ),
        (
            &["--resume", "1111111111114111811111111111111F"],
            Some("1111111111114111811111111111111f"),
        ),
        // --last wins over an id
        (&["--resume", H1, "--last"], None),
        (&["--resume", "--last"], None),
        (&["--resume", "nope"], None),
        (&["--resume", H1, "--resume", H2], None),
        (&["--", "--resume", H1], None),
    ] {
        assert_eq!(o.recorded_id(&strings(args)).as_deref(), want, "{args:?}");
    }
    for (args, want) in [
        (&["--resume", "--last"][..], true),
        (&["--resume", H1, "--last"], true),
        (&["--resume", "nope"], true),
        (&["--resume", H1, "--resume", H2], true),
        (&["--resume", H1], false),
        (&["-t", "x"], false),
        (&[], false),
    ] {
        assert_eq!(o.resumes_unnamed(&strings(args)), want, "{args:?}");
    }
}

#[test]
fn openhands_finds_the_conversation_born_in_this_folder() {
    let home = TempDir::new();
    let h = home.path();
    let (old, late) = (now() - MIN, now() + Duration::from_secs(3));
    oh_conv(h, H1, "/w", "finished", Some(old), old);
    oh_conv(h, H2, "/w", "idle", Some(late), late);
    oh_conv(h, H3, "/elsewhere", "running", Some(late), late);
    let got = openhands().find(&pod(Some(h))).unwrap().unwrap();
    assert_eq!(got.sid, H2);
    assert!(
        got.busy_known && !got.busy && !got.empty && !got.pinned,
        "{got:?}"
    );
    assert!(got.active.is_some());
    for (status, busy) in [
        ("running", true),
        ("finished", false),
        ("paused", false),
        ("error", false),
        ("stuck", false),
    ] {
        oh_conv(h, H2, "/w", status, Some(late), late);
        let got = openhands().find(&pod(Some(h))).unwrap().unwrap();
        assert!(
            got.busy_known && got.busy == busy && !got.pinned,
            "{status}: {got:?}"
        );
    }
    // waiting on the user's approval: a thaw might run the action unapproved, so it pins
    oh_conv(h, H2, "/w", "waiting_for_confirmation", Some(late), late);
    let got = openhands().find(&pod(Some(h))).unwrap().unwrap();
    assert!(
        got.busy && got.pinned && !got.pinned_why.is_empty(),
        "{got:?}"
    );
    // a status cryopod does not know: busy unknown
    oh_conv(h, H2, "/w", "deleting", Some(late), late);
    assert!(!openhands().find(&pod(Some(h))).unwrap().unwrap().busy_known);
    // the recorded conversation, resumed (its state rewritten since)
    let home = TempDir::new();
    oh_conv(home.path(), H1, "/w", "idle", Some(old), late);
    let mut p = pod(Some(home.path()));
    p.recorded = Some(H1.into());
    assert_eq!(openhands().find(&p).unwrap().unwrap().sid, H1);
}

#[test]
fn openhands_refuses_to_guess() {
    let o = openhands();
    let home = TempDir::new();
    let h = home.path();
    let (old, late) = (now() - MIN, now() + Duration::from_secs(3));
    // nothing written yet (openhands writes on the first message): nothing
    assert!(o.find(&pod(Some(h))).unwrap().is_none());
    oh_conv(h, H1, "/w", "finished", Some(old), old);
    assert!(o.find(&pod(Some(h))).unwrap().is_none());
    // a new conversation folder with no state yet (a /new): it cannot be placed, refuse
    oh_conv(h, H2, "/w", "idle", Some(late), late);
    fs::create_dir_all(h.join(H3).join("events")).unwrap();
    assert!(ambiguous(&o.find(&pod(Some(h)))));
    // two new conversations here: refuse
    oh_conv(h, H3, "/w", "idle", Some(late), late);
    assert!(ambiguous(&o.find(&pod(Some(h)))));
    // an older conversation was opened since the pod started (/history): refuse
    let home = TempDir::new();
    let h = home.path();
    oh_conv(h, H1, "/w", "idle", Some(old), late);
    oh_conv(h, H2, "/w", "idle", Some(late), late);
    assert!(ambiguous(&o.find(&pod(Some(h)))));
    // a recorded pod and a new conversation: refuse
    oh_conv(h, H1, "/w", "idle", Some(old), old);
    let mut p = pod(Some(h));
    p.recorded = Some(H1.into());
    assert!(ambiguous(&o.find(&p)));
    // --resume --last: refuse
    let mut p = pod(Some(h));
    p.unknown_resume = true;
    assert!(ambiguous(&o.find(&p)));
    // a rival pod here started first
    let home = TempDir::new();
    oh_conv(home.path(), H2, "/w", "idle", Some(late), late);
    let mut p = pod(Some(home.path()));
    p.rivals = vec![Rival {
        id: 9,
        started: now(),
        sid: String::new(),
        frozen: false,
    }];
    assert!(ambiguous(&o.find(&p)));
    // a broken state file on a new conversation refuses
    write(home.path().join(H2).join("base_state.json"), "{");
    assert!(ambiguous(&o.find(&pod(Some(home.path())))));
}

/// The openhands CLI writes a conversation on the first message: one from before anyone typed into the
/// pod is another run's (`openhands --headless -t`), unless the pod started with `-t`/`-f`.
#[test]
fn openhands_needs_a_key_typed_before_the_conversation() {
    let home = TempDir::new();
    let late = now() + Duration::from_secs(3);
    oh_conv(home.path(), H2, "/w", "idle", Some(late), late);
    let mut p = pod(Some(home.path()));
    p.prompt_since = None;
    assert!(ambiguous(&openhands().find(&p)), "nothing typed yet");
    p.prompt_since = Some(now() + MIN);
    assert!(
        openhands().find(&p).unwrap().is_none(),
        "born before the first key"
    );
    for args in [&["-t", "fix it"][..], &["--file=task.md"]] {
        p.args = strings(args);
        assert_eq!(openhands().find(&p).unwrap().unwrap().sid, H2, "{args:?}");
    }
}

/// Review r1 #3 for openhands: unknown typing with a new conversation refuses; one born before
/// the first key and written after it (a switch) refuses.
#[test]
fn r1_03_openhands_unknown_typing_or_a_switch_refuses() {
    let home = TempDir::new();
    let h = home.path();
    let ago = |s| now() - Duration::from_secs(s);
    let late = now() + Duration::from_secs(3);
    oh_conv(h, H1, "/w", "idle", Some(ago(600)), ago(600));
    oh_conv(h, H2, "/w", "idle", Some(late), late);
    let mut p = pod(Some(h));
    p.prompt_since = None;
    p.recorded = Some(H1.into());
    assert!(
        ambiguous(&openhands().find(&p)),
        "fell back to the recorded conversation"
    );
    let home = TempDir::new();
    let h = home.path();
    oh_conv(h, H1, "/w", "idle", Some(ago(60)), ago(10));
    oh_conv(h, H2, "/w", "idle", Some(ago(5)), ago(5));
    let mut p = pod(Some(h));
    p.started = ago(100);
    p.prompt_since = Some(ago(40));
    assert!(ambiguous(&openhands().find(&p)), "missed the switch");
}

#[test]
fn openhands_home_follows_its_env() {
    let _lock = env_lock();
    let keys = [
        "OPENHANDS_CONVERSATIONS_DIR",
        "OPENHANDS_PERSISTENCE_DIR",
        "HOME",
    ];
    let old = keys.map(|k| (k, env::var_os(k)));
    env::set_var("HOME", "/h");
    env::remove_var("OPENHANDS_CONVERSATIONS_DIR");
    env::remove_var("OPENHANDS_PERSISTENCE_DIR");
    assert_eq!(
        openhands().home(),
        Some(PathBuf::from("/h/.openhands/conversations"))
    );
    env::set_var("OPENHANDS_PERSISTENCE_DIR", "/p");
    assert_eq!(openhands().home(), Some(PathBuf::from("/p/conversations")));
    env::set_var("OPENHANDS_CONVERSATIONS_DIR", "/c");
    assert_eq!(openhands().home(), Some(PathBuf::from("/c")));
    for (k, v) in old {
        match v {
            Some(v) => env::set_var(k, v),
            None => env::remove_var(k),
        }
    }
}

#[test]
fn openhands_resume_argv() {
    let o = openhands();
    let full = Info {
        sid: H2.into(),
        ..Info::default()
    };
    for (args, want) in [
        (&[][..], format!("openhands --resume {H2}")),
        (
            &["--always-approve"],
            format!("openhands --always-approve --resume {H2}"),
        ),
        (
            &["--resume", H1, "--llm-approve"],
            format!("openhands --llm-approve --resume {H2}"),
        ),
        (
            &["--resume", "--last", "--override-with-envs"],
            format!("openhands --override-with-envs --resume {H2}"),
        ),
        (
            &["-t", "fix the bug", "--yolo"],
            format!("openhands --yolo --resume {H2}"),
        ),
        (
            &["-f", "task.md", "--exit-without-confirmation"],
            format!("openhands --exit-without-confirmation --resume {H2}"),
        ),
        (
            &["--task=x", "--", "-t"],
            format!("openhands --resume {H2}"),
        ),
    ] {
        assert_eq!(
            o.resume_argv("openhands", &strings(args), &full).join(" "),
            want,
            "{args:?}"
        );
    }
}

// ---- droid ----

thread_local! {
    /// Each droid session file's birth time as `droid_session` set it: a file's real birth
    /// time cannot be set, and its mtime is the write time the adapter also reads.
    static DROID_BORN: std::cell::RefCell<std::collections::HashMap<PathBuf, SystemTime>> =
        std::cell::RefCell::default();
}

/// A droid adapter that reads the birth times `droid_session` recorded.
fn droid() -> Droid {
    let mut d = Droid::new(Path::new(""), Path::new(""));
    d.born = |p| DROID_BORN.with(|b| b.borrow().get(p).copied());
    d
}

/// `<home>/sessions/-w/<id>.jsonl` born (and last written) at `born`, with `lines` messages;
/// `extra` goes into its `session_start` line.
fn droid_session(home: &Path, id: &str, born: SystemTime, lines: usize, extra: &serde_json::Value) {
    let mut start = json!({"type": "session_start", "id": id, "title": format!("title {id}"),
                           "owner": "me", "version": 2, "cwd": "/w"});
    if let (Some(s), Some(e)) = (start.as_object_mut(), extra.as_object()) {
        s.extend(e.clone());
    }
    let mut body = format!("{start}\n");
    for i in 0..lines {
        let _ = writeln!(
            body,
            "{{\"type\":\"message\",\"id\":\"m{i}\",\"timestamp\":\"2026-12-01T00:00:00Z\"}}"
        );
    }
    let path = home.join("sessions/-w").join(format!("{id}.jsonl"));
    write(&path, &body);
    set_mtime(&path, born);
    DROID_BORN.with(|b| b.borrow_mut().insert(path, born));
}

#[test]
fn droid_args() {
    let d = droid();
    for args in [
        &[][..],
        &["review app.tsx"],
        &["--resume", U1],
        &["-r", U1],
        &["resume", U1],
        &["resume"],
        &["--resume", "--last"],
        &["--fork", U1],
        &["--auto", "high"],
    ] {
        assert!(d.interactive(&strings(args)), "{args:?}");
    }
    for args in [
        &["exec", "-s", U1, "hi"][..],
        &["mcp", "list"],
        &["search", "x"],
        &["doctor"],
        &["-v"],
        &["--help"],
    ] {
        assert!(!d.interactive(&strings(args)), "{args:?}");
    }
    for (args, want) in [
        (&["--resume", U1][..], Some(U1)),
        (&["-r", U1], Some(U1)),
        (&["--resume=11111111-1111-4111-8111-111111111111"], Some(U1)),
        (
            &[
                "--resume",
                "https://app.factory.ai/sessions/11111111-1111-4111-8111-111111111111",
            ],
            Some(U1),
        ),
        (&["resume", U1], Some(U1)),
        (&["resume", U1, "and go on"], Some(U1)),
        (&["--resume"], None),
        (&["--resume", "--last"], None),
        (&["--resume", "some prompt"], None),
        (&["resume"], None),
        (&["resume", "--last"], None),
        // a fork makes a new session
        (&["--fork", U1], None),
        (&["resume", U1, "--fork"], None),
        (&["-r", U1, "-r", U2], None),
        (&["-ar", U1], None),
    ] {
        assert_eq!(d.recorded_id(&strings(args)).as_deref(), want, "{args:?}");
    }
    for (args, want) in [
        (&["--resume"][..], true),
        (&["-r"], true),
        (&["--resume", "--last"], true),
        (&["--resume", "some prompt"], true),
        (&["resume"], true),
        (&["resume", "--last"], true),
        (&["-r", U1, "-r", U2], true),
        (&["-ar", U1], true),
        (&["--resume", U1], false),
        (&["resume", U1], false),
        (&["--fork", U1], false),
        (&["resume", U1, "--fork"], false),
        (&["review app.tsx"], false),
        (&[], false),
    ] {
        assert_eq!(d.resumes_unnamed(&strings(args)), want, "{args:?}");
    }
}

/// Review r1 #5: words after `--` are a prompt, never the `resume` subcommand.
/// Review r1 #6: a prompt starting with `- ` is not a cluster of short flags.
#[test]
fn r1_05_06_droid_prompt_words() {
    let d = droid();
    assert_eq!(d.recorded_id(&strings(&["--", "resume", U1])), None);
    assert!(!d.resumes_unnamed(&strings(&["--", "resume", U1])));
    assert!(!d.resumes_unnamed(&strings(&["--", "resume"])));
    assert!(!d.resumes_unnamed(&strings(&["- review app.tsx"])));
    assert_eq!(
        d.recorded_id(&strings(&["-r", U1, "- run the tests"]))
            .as_deref(),
        Some(U1)
    );
}

/// Review r3 #5 for droid: a thawed fork child within the slack still finds itself.
#[test]
fn r3_05_droid_thawed_fork_finds_its_recorded_child() {
    let home = TempDir::new();
    let h = home.path();
    droid_session(h, U1, now() - MIN * 10, 4, &json!({}));
    droid_session(h, U3, now(), 2, &json!({"parent": U1}));
    let mut p = pod(Some(h));
    p.args = strings(&["--resume", U3]);
    p.recorded = Some(U3.into());
    assert_eq!(droid().find(&p).unwrap().unwrap().sid, U3);
}

#[test]
fn droid_finds_the_session_born_in_this_folder() {
    let home = TempDir::new();
    let h = home.path();
    let (old, late) = (now() - MIN, now() + Duration::from_secs(3));
    droid_session(h, U1, old, 4, &json!({}));
    droid_session(h, U2, late, 2, &json!({}));
    // a sub-agent's session has a calling session: never the pod's chat
    droid_session(
        h,
        U3,
        late,
        1,
        &json!({"callingSessionId": U2, "callingToolUseId": "t1"}),
    );
    let got = droid().find(&pod(Some(h))).unwrap().unwrap();
    assert_eq!(
        (got.sid.as_str(), got.title.as_str()),
        (U2, "title 22222222-2222-4222-8222-222222222222")
    );
    assert!(
        !got.empty && !got.busy_known && got.active.is_some(),
        "{got:?}"
    );
    // droid writes the session's first line when the TUI opens: one line is an empty session
    droid_session(h, U2, late, 0, &json!({}));
    assert!(droid().find(&pod(Some(h))).unwrap().unwrap().empty);
    // a pod started with --fork owns the fork, which names its parent
    let home = TempDir::new();
    droid_session(home.path(), U1, old, 4, &json!({}));
    droid_session(home.path(), U2, late, 4, &json!({"parent": U1}));
    let mut p = pod(Some(home.path()));
    p.args = strings(&["--fork", U1]);
    assert_eq!(droid().find(&p).unwrap().unwrap().sid, U2);
    // the recorded session, resumed
    let home = TempDir::new();
    droid_session(home.path(), U1, old, 4, &json!({}));
    let mut p = pod(Some(home.path()));
    p.recorded = Some(U1.into());
    assert_eq!(droid().find(&p).unwrap().unwrap().sid, U1);
}

#[test]
fn droid_refuses_to_guess() {
    let d = droid();
    let home = TempDir::new();
    let h = home.path();
    let (old, late) = (now() - MIN, now() + Duration::from_secs(3));
    assert!(d.find(&pod(Some(h))).unwrap().is_none());
    // a /fork, /compress or /handoff in the TUI moved the chat to a child session: refuse. Its
    // parent is old, so the child is the only new session and only the child guard can refuse.
    droid_session(h, U1, old, 2, &json!({}));
    droid_session(h, U3, late, 1, &json!({"parent": U1}));
    assert!(ambiguous(&d.find(&pod(Some(h)))));
    // two new sessions (a /new, or another droid here): refuse
    droid_session(h, U2, late, 2, &json!({}));
    droid_session(h, U3, late, 1, &json!({}));
    assert!(ambiguous(&d.find(&pod(Some(h)))));
    // an unreadable new session file: refuse
    write(h.join("sessions/-w").join(format!("{U3}.jsonl")), "{");
    assert!(ambiguous(&d.find(&pod(Some(h)))));
    // an older session written to since the pod started (/sessions in the TUI): refuse
    let home = TempDir::new();
    let h = home.path();
    // (born stays old: only the write time moves)
    droid_session(h, U1, old, 4, &json!({}));
    set_mtime(&h.join("sessions/-w").join(format!("{U1}.jsonl")), late);
    droid_session(h, U2, late, 1, &json!({}));
    assert!(ambiguous(&d.find(&pod(Some(h)))));
    // a recorded pod and a new session: refuse
    droid_session(h, U1, old, 4, &json!({}));
    let mut p = pod(Some(h));
    p.recorded = Some(U1.into());
    assert!(ambiguous(&d.find(&p)));
    // --resume --last: refuse
    let mut p = pod(Some(h));
    p.unknown_resume = true;
    assert!(ambiguous(&d.find(&p)));
    // a rival pod here started first
    let home = TempDir::new();
    droid_session(home.path(), U2, late, 1, &json!({}));
    let mut p = pod(Some(home.path()));
    p.rivals = vec![Rival {
        id: 9,
        started: now(),
        sid: String::new(),
        frozen: false,
    }];
    assert!(ambiguous(&d.find(&p)));
    // --cwd or a worktree moves the session to another folder: nothing
    for args in [&["--cwd", "/x"][..], &["-w"], &["--worktree-dir=/t"]] {
        let mut p = pod(Some(home.path()));
        p.args = strings(args);
        assert!(d.find(&p).unwrap().is_none(), "{args:?}");
    }
    // a session whose start line names another folder (a name collision) is not this folder's
    let home = TempDir::new();
    droid_session(home.path(), U2, late, 1, &json!({"cwd": "/other/w"}));
    assert!(d.find(&pod(Some(home.path()))).unwrap().is_none());
}

/// Without the test seam the adapter reads the file system's birth time, which this OS gives.
#[test]
fn droid_reads_real_birth_times() {
    let home = TempDir::new();
    let path = home.path().join("f.jsonl");
    write(&path, "x");
    let d = Droid::new(Path::new(""), Path::new(""));
    let born = (d.born)(&path).expect("this OS gives birth times");
    assert!(born <= SystemTime::now() && born >= now() - MIN, "{born:?}");
}

#[test]
fn droid_home_follows_its_env() {
    let _lock = env_lock();
    let old = ["FACTORY_HOME_OVERRIDE", "HOME"].map(|k| (k, env::var_os(k)));
    env::set_var("HOME", "/h");
    env::remove_var("FACTORY_HOME_OVERRIDE");
    assert_eq!(droid().home(), Some(PathBuf::from("/h/.factory")));
    env::set_var("FACTORY_HOME_OVERRIDE", "/o");
    assert_eq!(droid().home(), Some(PathBuf::from("/o/.factory")));
    for (k, v) in old {
        match v {
            Some(v) => env::set_var(k, v),
            None => env::remove_var(k),
        }
    }
}

#[test]
fn droid_folder_name_is_the_real_path_with_dashes() {
    assert_eq!(droid_folder("/Users/a/my-proj"), "-Users-a-my-proj");
    assert_eq!(droid_folder("/a//b/"), "-a-b");
}

#[test]
fn droid_resume_argv() {
    let d = droid();
    let full = Info {
        sid: U2.into(),
        ..Info::default()
    };
    for (args, want) in [
        (&[][..], format!("droid --resume {U2}")),
        (
            &["review app.tsx", "--auto", "high"],
            format!("droid --auto high --resume {U2}"),
        ),
        (
            &["-r", U1, "--settings", "s.json"],
            format!("droid --settings s.json --resume {U2}"),
        ),
        (
            &["--resume", "--last", "--use-spec"],
            format!("droid --use-spec --resume {U2}"),
        ),
        (
            &["--fork", U1, "--append-system-prompt", "be brief"],
            format!("droid --append-system-prompt be brief --resume {U2}"),
        ),
        (
            &["resume", U1, "go on", "--fork"],
            format!("droid --resume {U2}"),
        ),
        (
            &["--use-spec", "--", "-r"],
            format!("droid --use-spec --resume {U2}"),
        ),
    ] {
        assert_eq!(
            d.resume_argv("droid", &strings(args), &full).join(" "),
            want,
            "{args:?}"
        );
    }
    let empty = Info {
        empty: true,
        ..full
    };
    assert_eq!(
        d.resume_argv("droid", &strings(&["--auto", "low", "hi"]), &empty)
            .join(" "),
        "droid --auto low"
    );
}

// ---- auggie ----

/// Without a file birth time: the header time stands in, as on a file system that has none.
fn auggie() -> Auggie {
    let mut a = Auggie::new(Path::new(""), Path::new(""));
    a.1 = |_| None;
    a
}

/// A session file of project `proj` (the pod's folder or its git root): a header born at
/// `born`, `messages` message lines and `extra` header fields; last written at `written`.
fn auggie_session(
    home: &Path,
    proj: &str,
    id: &str,
    born: SystemTime,
    written: SystemTime,
    messages: usize,
    extra: &serde_json::Value,
) {
    let mut head = json!({"type": "session", "version": 3, "id": id,
                          "timestamp": super::rfc3339(born), "cwd": proj});
    if let (Some(h), Some(e)) = (head.as_object_mut(), extra.as_object()) {
        h.extend(e.clone());
    }
    let mut body = format!("{head}\n");
    for i in 0..messages {
        let _ = writeln!(
            body,
            "{{\"type\":\"message\",\"id\":\"{i:08x}\",\"message\":{{\"role\":\"user\"}}}}"
        );
    }
    let path = home
        .join("sessions-v2")
        .join(auggie_folder(proj))
        .join(format!("{id}.jsonl"));
    write(&path, &body);
    set_mtime(&path, written);
}

#[test]
fn auggie_args() {
    let a = auggie();
    for args in [
        &[][..],
        &["fix the bug"],
        &["@src/main.rs", "explain"],
        &["--session", U1],
        &["-c"],
        &["-r"],
        &["--model", "opus", "-ne"],
        &["--model", "m", "list"],
    ] {
        assert!(a.interactive(&strings(args)), "{args:?}");
    }
    for args in [
        &["-p", "hi"][..],
        &["--print", "hi"],
        &["--mode", "json"],
        &["--acp"],
        &["--list-models"],
        &["list"],
        &["session", "list"],
        &["mcp"],
        &["auth", "login"],
        &["-v"],
        &["--help"],
    ] {
        assert!(!a.interactive(&strings(args)), "{args:?}");
    }
    for (args, want) in [
        (&["--session", U1][..], Some(U1)),
        (
            &["--session=11111111-1111-4111-8111-111111111111", "hi"],
            Some(U1),
        ),
        // a prefix may match several sessions (the newest wins), a path names a file
        (&["--session", "1111"], None),
        (
            &["--session", "/x/11111111-1111-4111-8111-111111111111.jsonl"],
            None,
        ),
        (&["--session"], None),
        (&["-c"], None),
        (&["-r"], None),
        (&["--session", U1, "-c"], None),
        (&["--fork", U1], None),
        (&["--session", U1, "--session", U2], None),
    ] {
        assert_eq!(a.recorded_id(&strings(args)).as_deref(), want, "{args:?}");
    }
    for (args, want) in [
        (&["-c"][..], true),
        (&["--continue"], true),
        (&["-r"], true),
        (&["--resume"], true),
        (&["--session", "1111"], true),
        (&["--session", "./s.jsonl"], true),
        (&["--session"], true),
        (&["--session", U1, "--session", U2], true),
        (&["--session", U1], false),
        (&["--fork", U1], false),
        (&["fix it"], false),
        (&[], false),
    ] {
        assert_eq!(a.resumes_unnamed(&strings(args)), want, "{args:?}");
    }
}

/// Review r1 #6 for auggie: a `- ` prompt holds no flags. Review r1 #8: `--fork` makes a new
/// session, and with `--session` auggie stops (`bYa`): no recorded id, not an unnamed resume.
#[test]
fn r1_06_08_auggie_dash_prompt_and_fork() {
    let a = auggie();
    assert!(!a.resumes_unnamed(&strings(&["- check this"])));
    assert_eq!(
        a.recorded_id(&strings(&["--session", U1, "- check this"]))
            .as_deref(),
        Some(U1)
    );
    for args in [
        &["--session", U1, "--fork", U2][..],
        &["--fork", U2, "--session", U1],
    ] {
        assert_eq!(a.recorded_id(&strings(args)), None, "{args:?}");
        assert!(!a.resumes_unnamed(&strings(args)), "{args:?}");
    }
}

#[test]
fn auggie_finds_the_session_of_this_project() {
    let home = TempDir::new();
    let h = home.path();
    let root = TempDir::new();
    let repo = root.path().join("repo");
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::create_dir_all(repo.join("sub")).unwrap();
    let repo_s = repo.to_string_lossy().into_owned();
    let (old, late) = (now() - MIN, now() + Duration::from_secs(3));
    auggie_session(h, &repo_s, U1, old, old, 4, &json!({}));
    auggie_session(h, &repo_s, U2, late, late, 2, &json!({}));
    // a session from a git subfolder is filed under the repository's root
    let p = PodView {
        cwd: format!("{repo_s}/sub"),
        ..pod(Some(h))
    };
    let got = auggie().find(&p).unwrap().unwrap();
    assert_eq!(got.sid, U2);
    assert!(
        !got.empty && !got.busy_known && got.active.is_some(),
        "{got:?}"
    );
    // a file with only its header (and no queued input) has no messages: empty
    auggie_session(h, &repo_s, U2, late, late, 0, &json!({}));
    assert!(auggie().find(&p).unwrap().unwrap().empty);
    // a pod started with --fork owns the fork, which names its parent file
    let home = TempDir::new();
    auggie_session(
        home.path(),
        "/w",
        U2,
        late,
        late,
        2,
        &json!({"parentSession": "/x/1.jsonl"}),
    );
    let mut p = pod(Some(home.path()));
    p.args = strings(&["--fork", U1]);
    assert_eq!(auggie().find(&p).unwrap().unwrap().sid, U2);
    // the recorded session, resumed
    let home = TempDir::new();
    auggie_session(home.path(), "/w", U1, old, late, 4, &json!({}));
    let mut p = pod(Some(home.path()));
    p.recorded = Some(U1.into());
    assert_eq!(auggie().find(&p).unwrap().unwrap().sid, U1);
}

#[test]
fn auggie_refuses_to_guess() {
    let a = auggie();
    let home = TempDir::new();
    let h = home.path();
    let (old, late) = (now() - MIN, now() + Duration::from_secs(3));
    // auggie writes a session only after the first reply: nothing yet, nothing to freeze
    assert!(a.find(&pod(Some(h))).unwrap().is_none());
    auggie_session(h, "/w", U1, old, old, 4, &json!({}));
    assert!(a.find(&pod(Some(h))).unwrap().is_none());
    // a header and queued input but no message: cannot tell, refuse (never "empty")
    let path = h
        .join("sessions-v2")
        .join(auggie_folder("/w"))
        .join(format!("{U2}.jsonl"));
    auggie_session(h, "/w", U2, late, late, 0, &json!({}));
    let body = fs::read_to_string(&path).unwrap();
    write(&path, &format!("{body}{{\"type\":\"queue_state\"}}\n"));
    assert!(a.find(&pod(Some(h))).unwrap().is_none());
    // a new child session (a /fork) moved the chat: refuse. Its parent is old, so the child is
    // the only new session and only the child guard can refuse.
    let forked = TempDir::new();
    let parent = forked
        .path()
        .join("sessions-v2")
        .join(auggie_folder("/w"))
        .join(format!("{U1}.jsonl"));
    auggie_session(forked.path(), "/w", U1, old, old, 4, &json!({}));
    auggie_session(
        forked.path(),
        "/w",
        U3,
        late,
        late,
        1,
        &json!({"parentSession": parent.to_string_lossy()}),
    );
    assert!(ambiguous(&a.find(&pod(Some(forked.path())))));
    // two new sessions: refuse
    auggie_session(h, "/w", U3, late, late, 1, &json!({}));
    assert!(ambiguous(&a.find(&pod(Some(h)))));
    // an unreadable new file: refuse
    write(
        h.join("sessions-v2")
            .join(auggie_folder("/w"))
            .join(format!("{U3}.jsonl")),
        "{",
    );
    assert!(ambiguous(&a.find(&pod(Some(h)))));
    // an older session written since the pod started (/resume in the TUI): refuse
    let home = TempDir::new();
    let h = home.path();
    auggie_session(h, "/w", U1, old, late, 4, &json!({}));
    auggie_session(h, "/w", U2, late, late, 1, &json!({}));
    assert!(ambiguous(&a.find(&pod(Some(h)))));
    // a recorded pod and a new session: refuse
    auggie_session(h, "/w", U1, old, old, 4, &json!({}));
    let mut p = pod(Some(h));
    p.recorded = Some(U1.into());
    assert!(ambiguous(&a.find(&p)));
    // -c took the latest session: refuse
    let mut p = pod(Some(h));
    p.unknown_resume = true;
    assert!(ambiguous(&a.find(&p)));
    // a rival pod in the project started first
    let home = TempDir::new();
    auggie_session(home.path(), "/w", U2, late, late, 1, &json!({}));
    let mut p = pod(Some(home.path()));
    p.rivals = vec![Rival {
        id: 9,
        started: now(),
        sid: String::new(),
        frozen: false,
    }];
    assert!(ambiguous(&a.find(&p)));
    // flags that move the project or the store, or keep no session: nothing
    for args in [
        &["-w", "/x"][..],
        &["--workspace-root=/x"],
        &["--session-dir", "/s"],
        &["--worktree"],
        &["--no-session"],
    ] {
        let mut p = pod(Some(home.path()));
        p.args = strings(args);
        assert!(a.find(&p).unwrap().is_none(), "{args:?}");
    }
    // a header naming another folder (`/a-b` and `/a/b` share a folder name): not ours
    let home = TempDir::new();
    let path = home
        .path()
        .join("sessions-v2")
        .join(auggie_folder("/w"))
        .join(format!("{U2}.jsonl"));
    write(
        &path,
        &format!(
            "{}\n",
            json!({"type": "session", "id": U2, "timestamp": super::rfc3339(late), "cwd": "/x"})
        ),
    );
    assert!(a.find(&pod(Some(home.path()))).unwrap().is_none());
}

/// Auggie writes a session after the first reply: one from before anyone typed into the pod is
/// another run's (`auggie -p`), unless the pod started with a first prompt.
#[test]
fn auggie_needs_a_key_typed_before_the_session() {
    let home = TempDir::new();
    let late = now() + Duration::from_secs(3);
    auggie_session(home.path(), "/w", U2, late, late, 2, &json!({}));
    let mut p = pod(Some(home.path()));
    p.prompt_since = None;
    assert!(ambiguous(&auggie().find(&p)), "nothing typed yet");
    p.prompt_since = Some(now() + MIN);
    assert!(
        auggie().find(&p).unwrap().is_none(),
        "born before the first key"
    );
    // `auggie "fix it"` sends its prompt with no key typed
    p.args = strings(&["fix it"]);
    assert_eq!(auggie().find(&p).unwrap().unwrap().sid, U2);
}

/// Review r1 #3 for auggie: unknown typing with a new session refuses; a session born before
/// the first key and written after it (a switch) refuses.
#[test]
fn r1_03_auggie_unknown_typing_or_a_switch_refuses() {
    let home = TempDir::new();
    let h = home.path();
    let late = now() + Duration::from_secs(3);
    auggie_session(
        h,
        "/w",
        U1,
        now() - MIN * 10,
        now() - MIN * 10,
        4,
        &json!({}),
    );
    auggie_session(h, "/w", U2, late, late, 2, &json!({}));
    let mut p = pod(Some(h));
    p.prompt_since = None;
    p.recorded = Some(U1.into());
    assert!(
        ambiguous(&auggie().find(&p)),
        "fell back to the recorded session"
    );
    let home = TempDir::new();
    let h = home.path();
    let ago = |s| now() - Duration::from_secs(s);
    auggie_session(h, "/w", U1, ago(60), ago(10), 2, &json!({}));
    auggie_session(h, "/w", U2, ago(5), ago(5), 1, &json!({}));
    let mut p = pod(Some(h));
    p.started = ago(100);
    p.prompt_since = Some(ago(40));
    assert!(ambiguous(&auggie().find(&p)), "missed the switch");
}

/// Review r2 #7: `auggie --fork <id>` writes the fork's file when it starts (`forkFrom`), before
/// any prompt, so that file is the pod's whatever was typed.
#[test]
fn r2_07_auggie_fork_file_is_written_at_start() {
    let home = TempDir::new();
    let h = home.path();
    let late = now() + Duration::from_secs(3);
    let parent = h
        .join("sessions-v2")
        .join(auggie_folder("/w"))
        .join(format!("{U1}.jsonl"));
    auggie_session(
        h,
        "/w",
        U1,
        now() - MIN * 10,
        now() - MIN * 10,
        4,
        &json!({}),
    );
    auggie_session(
        h,
        "/w",
        U3,
        late,
        late + MIN,
        5,
        &json!({"parentSession": parent.to_string_lossy()}),
    );
    let mut p = pod(Some(h));
    p.args = strings(&["--fork", U1]);
    for prompted in [None, Some(now() + MIN / 2)] {
        p.prompt_since = prompted;
        assert_eq!(auggie().find(&p).unwrap().unwrap().sid, U3, "{prompted:?}");
    }
}

/// Review r3 #5: a pod thawed into its fork (recorded, no `--fork` any more) within the slack
/// of the fork's birth still finds its recorded session.
#[test]
fn r3_05_auggie_thawed_fork_finds_its_recorded_child() {
    let home = TempDir::new();
    let h = home.path();
    let parent = h
        .join("sessions-v2")
        .join(auggie_folder("/w"))
        .join(format!("{U1}.jsonl"));
    auggie_session(
        h,
        "/w",
        U1,
        now() - MIN * 10,
        now() - MIN * 10,
        4,
        &json!({}),
    );
    auggie_session(
        h,
        "/w",
        U3,
        now(),
        now(),
        5,
        &json!({"parentSession": parent.to_string_lossy()}),
    );
    let mut p = pod(Some(h));
    p.args = strings(&["--session", U3]);
    p.recorded = Some(U3.into());
    assert_eq!(auggie().find(&p).unwrap().unwrap().sid, U3);
}

#[test]
fn auggie_home_and_folder_names() {
    assert_eq!(auggie_folder("/Users/a/proj"), "--Users-a-proj--");
    assert_eq!(auggie_folder("/a:b\\c"), "--a-b-c--");
    let _lock = env_lock();
    let keys = ["AUGGIE_CODING_AGENT_DIR", "AUGMENT_CACHE_DIR", "HOME"];
    let old = keys.map(|k| (k, env::var_os(k)));
    env::set_var("HOME", "/h");
    env::remove_var("AUGGIE_CODING_AGENT_DIR");
    env::remove_var("AUGMENT_CACHE_DIR");
    assert_eq!(auggie().home(), Some(PathBuf::from("/h/.augment")));
    env::set_var("AUGMENT_CACHE_DIR", "~/cache");
    assert_eq!(auggie().home(), Some(PathBuf::from("/h/cache")));
    env::set_var("AUGGIE_CODING_AGENT_DIR", "/a");
    assert_eq!(auggie().home(), Some(PathBuf::from("/a")));
    for (k, v) in old {
        match v {
            Some(v) => env::set_var(k, v),
            None => env::remove_var(k),
        }
    }
}

#[test]
fn auggie_resume_argv() {
    let a = auggie();
    let full = Info {
        sid: U2.into(),
        ..Info::default()
    };
    for (args, want) in [
        (&[][..], format!("auggie --session {U2}")),
        (
            &["fix the bug", "--model", "opus"],
            format!("auggie --model opus --session {U2}"),
        ),
        (
            &["--session", U1, "-ne", "--rule", "r.md"],
            format!("auggie -ne --rule r.md --session {U2}"),
        ),
        (
            &["-c", "--show-cost"],
            format!("auggie --show-cost --session {U2}"),
        ),
        (
            &["-r", "@a.rs", "explain"],
            format!("auggie --session {U2}"),
        ),
        (
            &["--fork", "1111", "--thinking", "high"],
            format!("auggie --thinking high --session {U2}"),
        ),
        (
            &["--verbose", "--", "-c"],
            format!("auggie --verbose --session {U2}"),
        ),
    ] {
        assert_eq!(
            a.resume_argv("auggie", &strings(args), &full).join(" "),
            want,
            "{args:?}"
        );
    }
    let empty = Info {
        empty: true,
        ..full
    };
    assert_eq!(
        a.resume_argv("auggie", &strings(&["--model", "m", "hi"]), &empty)
            .join(" "),
        "auggie --model m"
    );
}

// ---- copilot ----

fn copilot() -> Copilot {
    Copilot::new(Path::new(""), Path::new(""))
}

/// `<home>/session-state/<id>/events.jsonl` with a start event, plus in-use locks for `pids`.
fn copilot_session(home: &Path, id: &str, pids: &[i32]) {
    let dir = home.join("session-state").join(id);
    write(
        dir.join("events.jsonl"),
        &format!(
            "{}\n",
            json!({"id": "e1", "timestamp": super::rfc3339(now()), "parentId": null, "type": "session.start",
                   "data": {"sessionId": id, "context": {"cwd": "/w"}}})
        ),
    );
    for p in pids {
        write(dir.join(format!("inuse.{p}.lock")), "");
    }
}

#[test]
fn copilot_args() {
    let c = copilot();
    for args in [
        &[][..],
        &["--session-id", U1],
        &["--resume=11111111-1111-4111-8111-111111111111"],
        &["-r", U1],
        &["--resume", "0cb916d", "--yolo"],
        &["-w", "fix", "--connect", "abc"],
        &["-r"],
        &["--continue"],
        &["-i", "fix the bug"],
        &["--model", "gpt-5", "--allow-all-tools"],
        &["-C", "/x"],
    ] {
        assert!(c.interactive(&strings(args)), "{args:?}");
    }
    for args in [
        &["-p", "hi"][..],
        &["--prompt=hi"],
        // copilot takes no bare prompt: an unquoted one is an error
        &["fix the bug"],
        &["login"],
        &["mcp", "list"],
        &["help", "sessions"],
        &["--acp"],
        &["--headless"],
        &["-v"],
        &["--help"],
    ] {
        assert!(!c.interactive(&strings(args)), "{args:?}");
    }
    for (args, want) in [
        (&["--session-id", U1][..], Some(U1)),
        (
            &["--session-id=11111111-1111-4111-8111-111111111111"],
            Some(U1),
        ),
        (&["--new-session-id", U1], Some(U1)),
        (&["--resume=11111111-1111-4111-8111-111111111111"], Some(U1)),
        (&["-r", U1], Some(U1)),
        // a prefix or a name picks a session by lookup
        (&["--resume=0cb916d"], None),
        (&["--resume", "my chat"], None),
        (&["-r"], None),
        (&["--continue"], None),
        // --continue wins over --session-id; --resume makes copilot skip it
        (&["--session-id", U1, "--continue"], None),
        (&["--session-id", U1, "--resume"], None),
        (&["--session-id", U1, "--session-id", U2], None),
        (&["--", "--session-id", U1], None),
    ] {
        assert_eq!(c.recorded_id(&strings(args)).as_deref(), want, "{args:?}");
    }
    for (args, want) in [
        (&["-r"][..], true),
        (&["--resume"], true),
        (&["--resume=0cb916d"], true),
        (&["--continue"], true),
        (&["--session-id", U1, "--continue"], true),
        (&["--session-id", "not-a-uuid"], true),
        (&["--session-id", U1, "--session-id", U2], true),
        (&["--session-id", U1], false),
        (&["-r", U1], false),
        (&["--model", "m"], false),
        (&[], false),
    ] {
        assert_eq!(c.resumes_unnamed(&strings(args)), want, "{args:?}");
    }
}

/// The pod's first start names the new session; a user who named or resumed one keeps theirs.
#[test]
fn copilot_presets_the_session_id_only_for_a_new_session() {
    let c = copilot();
    for args in [&[][..], &["--model", "gpt-5"], &["-i", "fix it"]] {
        let got = c.preset_session(&strings(args)).unwrap();
        let (head, tail) = got.split_at(args.len());
        assert_eq!(head, strings(args), "{args:?}");
        assert_eq!(tail[0], "--session-id", "{got:?}");
        assert!(is_uuid(&tail[1]) && tail.len() == 2, "{got:?}");
        // the preset args record that id
        assert_eq!(c.recorded_id(&got).as_deref(), Some(tail[1].as_str()));
    }
    // two pods never share a preset id
    assert_ne!(c.preset_session(&[]), c.preset_session(&[]));
    for args in [
        &["--session-id", U1][..],
        &["--new-session-id", U1],
        &["--resume", U1],
        &["--resume=0cb916d"],
        &["-r"],
        &["--continue"],
        &["-p", "hi"],
        // copilot reads no --session-id for these
        &["--cloud"],
        &["--connect"],
        &["--ahp"],
    ] {
        assert_eq!(c.preset_session(&strings(args)), None, "{args:?}");
    }
}

/// Review r1 #6 for copilot: `-i "- run the tests"` is a prompt, so the first start still
/// names its session.
#[test]
fn r1_06_copilot_dash_prompt_gets_the_preset() {
    let c = copilot();
    let args = strings(&["-i", "- run the tests"]);
    assert!(!c.resumes_unnamed(&args));
    let got = c.preset_session(&args).unwrap();
    assert_eq!(
        &got[..3],
        ["-i", "- run the tests", "--session-id"],
        "{got:?}"
    );
}

#[test]
fn copilot_finds_its_recorded_session() {
    let c = copilot();
    let home = TempDir::new();
    let h = home.path();
    let mut p = pod(Some(h));
    p.child = 4242;
    p.recorded = Some(U1.into());
    // no in-use lock of the pod's process on the session yet: nothing proves it holds it
    assert!(c.find(&p).unwrap().is_none());
    copilot_session(h, U1, &[99]);
    assert!(c.find(&p).unwrap().is_none(), "another process's lock");
    copilot_session(h, U1, &[4242]);
    copilot_session(h, U2, &[99]);
    let got = c.find(&p).unwrap().unwrap();
    assert_eq!(got.sid, U1);
    assert!(
        !got.empty && !got.busy_known && got.active.is_some(),
        "{got:?}"
    );
    // --config-dir moves the store
    let cfg = TempDir::new();
    copilot_session(cfg.path(), U1, &[4242]);
    let mut q = p;
    q.home = None;
    q.args = strings(&["--config-dir", &cfg.path().to_string_lossy()]);
    assert_eq!(c.find(&q).unwrap().unwrap().sid, U1);
}

#[test]
fn copilot_refuses_to_guess() {
    let c = copilot();
    let home = TempDir::new();
    let h = home.path();
    // no recorded id (the pod resumed by name or position): refuse or nothing
    assert!(c.find(&pod(Some(h))).unwrap().is_none());
    let mut p = pod(Some(h));
    p.unknown_resume = true;
    assert!(ambiguous(&c.find(&p)));
    // this pod's process holds another session too (/new, /resume, /fork): refuse
    copilot_session(h, U1, &[4242]);
    copilot_session(h, U2, &[7]);
    let mut p = pod(Some(h));
    p.child = 1;
    p.child_tree = vec![7];
    p.recorded = Some(U1.into());
    assert!(ambiguous(&c.find(&p)));
    // a worktree start runs elsewhere; a cloud, remote or AHP session is not in the local
    // store; a `~` config dir the shell did not expand: nothing
    for args in [
        &["-w"][..],
        &["--cloud"],
        &["--connect"],
        &["--ahp"],
        &["--config-dir=~/cp"],
    ] {
        let mut p = pod(Some(h));
        p.child = 4242;
        p.recorded = Some(U1.into());
        p.args = strings(args);
        assert!(c.find(&p).unwrap().is_none(), "{args:?}");
    }
}

#[test]
fn copilot_resume_argv() {
    let c = copilot();
    let full = Info {
        sid: U2.into(),
        ..Info::default()
    };
    for (args, want) in [
        (&[][..], format!("copilot --session-id {U2}")),
        (
            &["--session-id", U1, "--model", "gpt-5"],
            format!("copilot --model gpt-5 --session-id {U2}"),
        ),
        (
            &["-i", "fix the bug", "--allow-all-tools"],
            format!("copilot --allow-all-tools --session-id {U2}"),
        ),
        (
            &["--resume=0cb916d", "--add-dir", "/d"],
            format!("copilot --add-dir /d --session-id {U2}"),
        ),
        (
            &["-r", U1, "-C", "/x"],
            format!("copilot -C /x --session-id {U2}"),
        ),
        (
            &["--continue", "--new-session-id", U1],
            format!("copilot --session-id {U2}"),
        ),
        (
            &["--yolo", "--", "-r"],
            format!("copilot --yolo --session-id {U2}"),
        ),
        // copilot exits when --name meets --session-id of an existing session
        (
            &["-n", "my chat", "--name=other", "--model", "gpt-5"],
            format!("copilot --model gpt-5 --session-id {U2}"),
        ),
    ] {
        assert_eq!(
            c.resume_argv("copilot", &strings(args), &full).join(" "),
            want,
            "{args:?}"
        );
    }
}

/// goose `/new` gives the new session the old session's `working_dir` (`create_successor_session`,
/// goose-cli/src/session/mod.rs:2124-2131). A pod in /w that resumed a session made in /x moves
/// to a new chat stored under /x, so that folder is searched too.
#[test]
fn goose_new_after_a_resume_from_another_folder() {
    let home = TempDir::new();
    let late = now() + Duration::from_secs(3);
    goose_db(
        home.path(),
        &[
            ("20261201_1", "/x", now() - MIN, "user", None, 3),
            ("20261201_2", "/x", late, "user", None, 2),
        ],
    );
    let mut p = pod(Some(home.path()));
    p.recorded = Some("20261201_1".into());
    let got = goose().find(&p);
    assert!(ambiguous(&got), "took {:?}", got.map(|i| i.map(|i| i.sid)));
}

/// auggie stamps the header when it starts (`newSession`, auggie-v2.mjs) but creates the file
/// after the first reply. A plain `auggie` pod's own session has a header from before the first
/// key and a file from after it: the file's birth time decides.
#[test]
fn auggie_header_from_startup_file_from_the_first_reply() {
    let home = TempDir::new();
    let h = home.path();
    let ago = |s| now() - Duration::from_secs(s);
    auggie_session(h, "/w", U2, ago(99), ago(60), 2, &json!({}));
    let mut p = pod(Some(h));
    p.started = ago(100);
    p.prompt_since = Some(ago(80));
    let mut a = auggie();
    a.1 = |_| Some(now() - Duration::from_secs(70));
    let r = a.find(&p);
    let sid = r
        .as_ref()
        .ok()
        .and_then(|o| o.as_ref())
        .map(|i| i.sid.clone());
    assert_eq!(sid.as_deref(), Some(U2), "{:?}", r.err());
    // a file from before the first key and written after it is still another run's
    a.1 = |_| Some(now() - Duration::from_secs(90));
    assert!(ambiguous(&a.find(&p)));
}

/// An old auggie session copied in with its times kept (`cp -p`, a sync) has a new file birth
/// but an old header: it is not the pod's.
#[test]
fn auggie_old_session_copied_in_is_not_new() {
    let home = TempDir::new();
    let h = home.path();
    let ago = |s| now() - Duration::from_secs(s);
    auggie_session(h, "/w", U2, ago(100_000), ago(100_000), 2, &json!({}));
    let mut p = pod(Some(h));
    p.started = ago(100);
    p.prompt_since = Some(ago(80));
    let mut a = auggie();
    a.1 = |_| Some(now() - Duration::from_secs(75));
    let got = a.find(&p);
    assert!(
        matches!(got, Ok(None)),
        "took {:?}",
        got.map(|i| i.map(|i| i.sid))
    );
}

/// A recorded goose session with no folder: `/new` copies that empty folder, so a newer
/// folderless session may be the pod's. Refuse (an old database may hold NULL there too).
#[test]
fn goose_recorded_session_without_a_folder() {
    let home = TempDir::new();
    goose_db(
        home.path(),
        &[
            ("20261201_1", "", now() - MIN, "user", None, 3),
            (
                "20261201_2",
                "",
                now() + Duration::from_secs(3),
                "user",
                None,
                2,
            ),
        ],
    );
    let mut p = pod(Some(home.path()));
    p.recorded = Some("20261201_1".into());
    let got = goose().find(&p);
    assert!(ambiguous(&got), "took {:?}", got.map(|i| i.map(|i| i.sid)));
}
