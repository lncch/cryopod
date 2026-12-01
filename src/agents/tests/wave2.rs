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

use super::super::goose::Goose;
use super::super::{is_uuid, names, new, rivals, Agent, FindError, Info, PodView, Rival};
use super::{now, pod, strings, write};
use crate::testutil::{env_lock, TempDir};

const MIN: Duration = Duration::from_secs(60);

fn ambiguous(r: &Result<Option<Info>, FindError>) -> bool {
    matches!(r, Err(FindError::Ambiguous(_)))
}

// ---- shared ----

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
    }];
    assert!(ambiguous(&g.find(&p)));
    // a store that is not a database refuses
    write(home.path().join("sessions/sessions.db"), "not sqlite");
    assert!(g.find(&pod(Some(home.path()))).is_err());
}

#[test]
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

