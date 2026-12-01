//! Hermes Agent: chats live in `<home>/state.db` (table `sessions`, read-only). Each open chat
//! leases its session in `<home>/runtime/active_sessions.json` with its pid, but the lease keeps
//! the id the chat started with: Hermes does not move it on `/new`, `/resume` or `/branch` (it
//! ends the old row instead), nor when its gateway hands a fresh chat another id (that id has
//! no row). So a leased id counts only while its row is live or compressed into one live child;
//! a lease naming no row falls back to the folder rule, and an ended row refuses.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde_json::Value;

use super::{
    born_after, clean_path, from_unix_secs_f64, has_flag, list, named, only, open_ro, pick, rows,
    unix_ms, Agent, Base, FindError, Info, Named, PodView, Row,
};
use crate::help::{self, Positionals};

/// The flags that take a value, from `hermes_cli/_parser.py`. Hermes' argparse help puts no
/// `<...>` around values, so it is not read at run time; a flag not listed here is a switch.
const FLAGS: &str = "Options:
  -z, --oneshot <PROMPT>
  --usage-file <PATH>
  -m, --model <MODEL>
  --provider <PROVIDER>
  --reasoning <LEVEL>
  -t, --toolsets <TOOLSETS>
  -r, --resume <SESSION>
  --in <DIR>
  -c, --continue [SESSION_NAME]
  -s, --skills <SKILLS>
  -p, --profile <NAME>
  -q, --query <QUERY>
  --query-file <PATH>
  --image <PATH>
  --base-url <URL>
  --api-key <KEY>
  --format <FORMAT>
  --max-turns <N>
  --run-budget <SECONDS>
  --source <SOURCE>
";

pub(super) struct Hermes(pub(super) Base);

impl Hermes {
    pub(super) fn new(bin: &Path, state_dir: &Path) -> Hermes {
        let mut b = Base::new("hermes", bin, state_dir);
        b.drop = HashSet::from([
            "-r",
            "--resume",
            "-c",
            "--continue",
            "--create-if-missing",
            "-w",
            "--worktree",
            "--in",
            "-q",
            "--query",
            "--query-file",
            "--image",
            "-z",
            "--oneshot",
        ]);
        // `-v` is chat's --verbose, not a version flag
        b.oneshot = HashSet::from([
            "-h",
            "--help",
            "-V",
            "--version",
            "-z",
            "--oneshot",
            "-Q",
            "--quiet",
            "--query-file",
        ]);
        b.home_env = Some("HERMES_HOME");
        b.home_dir = Some(".hermes");
        b.load = Box::new(|_| help::parse(FLAGS, "hermes"));
        Hermes(b)
    }
}

/// A lease from `<home>/runtime/active_sessions.json`: `{"entries": [{pid, session_id,
/// started_at}]}` (or a bare list, which Hermes also reads).
struct Lease {
    pid: i64,
    sid: String,
    started: Option<std::time::SystemTime>,
}

fn leases(home: &Path) -> Vec<Lease> {
    let Some(v) = fs::read(home.join("runtime").join("active_sessions.json"))
        .ok()
        .and_then(|d| serde_json::from_slice::<Value>(&d).ok())
    else {
        return Vec::new();
    };
    let entries = v.get("entries").unwrap_or(&v);
    entries
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let pid = match e.get("pid")? {
                Value::Number(n) => n.as_i64()?,
                Value::String(s) => s.trim().parse().ok()?,
                _ => return None,
            };
            Some(Lease {
                pid,
                sid: e.get("session_id")?.as_str()?.to_owned(),
                started: e
                    .get("started_at")
                    .and_then(Value::as_f64)
                    .and_then(from_unix_secs_f64),
            })
        })
        .collect()
}

/// A row Hermes forked off a session (a branch, a delegated worker, a reset): not the chat's
/// continuation.
fn forked(r: &Row) -> bool {
    serde_json::from_str::<Value>(r.str("model_config")).is_ok_and(|v| {
        ["_branched_from", "_delegate_from", "_reset_from"]
            .iter()
            .any(|k| v.get(k).is_some_and(|x| !x.is_null()))
    })
}

fn row(con: &Connection, id: &str) -> Result<Option<Row>, FindError> {
    Ok(rows(con, "SELECT * FROM sessions WHERE id = ?1", [id])?.pop())
}

/// The live session `start` continues in: a row ended by compression goes on in its one
/// continuation; a row ended any other way means the chat moved on to a session cryopod cannot
/// name.
fn live_tip(con: &Connection, start: Row) -> Result<Row, FindError> {
    let mut cur = start;
    let mut seen = HashSet::new();
    loop {
        let id = cur.str("id").to_owned();
        if !seen.insert(id.clone()) {
            return Err(FindError::Ambiguous(format!(
                "hermes session {id} is in a compression loop; cryopod will not guess"
            )));
        }
        if cur.is_null("ended_at") {
            return Ok(cur);
        }
        let reason = cur.str("end_reason");
        if reason != "compression" {
            return Err(FindError::Ambiguous(format!(
                "hermes session {id} ended ({reason}) while this pod runs: the chat moved to another session (/new, /resume or /branch) that cryopod cannot name; restart it with --resume <id> to freeze it"
            )));
        }
        let sql = "SELECT * FROM sessions WHERE parent_session_id = ?1 AND COALESCE(source, '') != 'tool'";
        let mut kids: Vec<Row> = rows(con, sql, [&id])?
            .into_iter()
            .filter(|r| !forked(r))
            .collect();
        let (Some(next), true) = (kids.pop(), kids.is_empty()) else {
            return Err(FindError::Ambiguous(format!(
                "hermes session {id} was compressed into no or several sessions; cryopod will not guess"
            )));
        };
        cur = next;
    }
}

/// The folder rule: the one chat row born in the pod's folder after it started, or the
/// recorded session, through `pick` (rivals, unnamed resumes).
fn by_folder(con: &Connection, pod: &PodView) -> Result<Option<Row>, FindError> {
    // `-w` runs in a new worktree folder cryopod does not know
    if has_flag(&pod.args, &["-w", "--worktree"]) {
        return Ok(None);
    }
    // `--in DIR` elsewhere: cryopod's rivals are the pods in this pod's own folder, so a pod
    // started in DIR would not count as one; refuse rather than take its session
    let folder = match named(&pod.args, &["--in"]) {
        Named::Absent => pod.cwd.clone(),
        Named::Id(dir) => clean_path(&Path::new(&pod.cwd).join(dir))
            .to_string_lossy()
            .into_owned(),
        Named::Unnamed => return Ok(None),
    };
    if folder != pod.cwd {
        return Ok(None);
    }
    // A row with a parent continues another session (compression, a fork): never a chat born
    // here. It is reached only through the chain of a session the pod is known to hold.
    let sql = "SELECT * FROM sessions WHERE cwd = ?1 AND started_at >= ?2 AND COALESCE(parent_session_id, '') = '' AND COALESCE(source, '') NOT IN ('oneshot', 'tool')";
    let floor = unix_ms(born_after(pod.started)) / 1000;
    let fresh = rows(con, sql, rusqlite::params![folder, floor])?;
    let recorded = pod.recorded_id();
    let rec = if recorded.is_empty() {
        None
    } else {
        row(con, recorded)?
    };
    let born = |r: &Row| r.secs("started_at");
    pick(fresh, rec, pod, |r| r.str("id"), born, "hermes")
}

const RESUME: [&str; 2] = ["-r", "--resume"];
const CONTINUE: [&str; 2] = ["-c", "--continue"];

/// `--resume latest` and `--resume @<name>` pick a session by position or name, not by id.
fn by_position(v: &str) -> bool {
    v == "latest" || v.starts_with('@')
}

/// Whether Hermes runs in a named profile's home that cryopod did not find a lease in.
fn other_profile(home: &Path, args: &[String]) -> bool {
    let sticky = fs::read_to_string(home.join("active_profile"))
        .is_ok_and(|p| !matches!(p.trim(), "" | "default"));
    sticky || has_flag(args, &["-p", "--profile"])
}

impl Agent for Hermes {
    fn base(&self) -> &Base {
        &self.0
    }

    /// Bare `hermes` and `hermes chat` start a chat; every other subcommand does not.
    fn interactive(&self, args: &[String]) -> bool {
        // `-c NAME`: the name is the value of -c, not a subcommand
        let mut words: Vec<String> = Vec::new();
        let mut it = args.iter().peekable();
        while let Some(a) = it.next() {
            words.push(a.clone());
            if CONTINUE.contains(&a.as_str()) {
                it.next_if(|v| !v.starts_with('-'));
            }
        }
        self.0.interactive(args)
            && help::positionals(&words, &self.0.help(&[]).flags)
                .first()
                .is_none_or(|w| w == "chat")
    }

    fn recorded_id(&self, args: &[String]) -> Option<String> {
        match named(args, &RESUME) {
            Named::Id(v) if !by_position(v) && !has_flag(args, &CONTINUE) => Some(v.to_owned()),
            _ => None,
        }
    }

    /// `--resume latest`, `@...` and `-c` (a name resolves to the newest of a chain) name no
    /// exact session.
    fn resumes_unnamed(&self, args: &[String]) -> bool {
        has_flag(args, &CONTINUE)
            || match named(args, &RESUME) {
                Named::Absent => false,
                Named::Unnamed => true,
                Named::Id(v) => by_position(v),
            }
    }

    fn find(&self, pod: &PodView) -> Result<Option<Info>, FindError> {
        let Some(home) = self.0.home_of(pod) else {
            return Ok(None);
        };
        let floor = born_after(pod.started);
        // `hermes -p <name>` keeps its lease and store in <home>/profiles/<name>
        let homes = std::iter::once(home.clone()).chain(list(&home.join("profiles"), |_| true));
        let mut mine: Vec<(PathBuf, String)> = Vec::new();
        for h in homes {
            for l in leases(&h) {
                // a lease from before the pod started belongs to a dead process with a reused pid
                if pod.pids().any(|p| i64::from(p) == l.pid)
                    && l.started.is_some_and(|t| t >= floor)
                {
                    mine.push((h.clone(), l.sid));
                }
            }
        }
        let store = mine.first().map(|(h, _)| h.clone());
        let leased = only(mine.into_iter().map(|(_, s)| s), "hermes")?;
        let store = match store {
            Some(h) => h,
            None if other_profile(&home, &pod.args) => return Ok(None),
            None => home,
        };
        let db = store.join("state.db");
        if !db.is_file() {
            return Ok(None);
        }
        let con = open_ro(&db)?;
        let leased = leased.map(|sid| row(&con, &sid)).transpose()?.flatten();
        let start = if leased.is_some() {
            leased
        } else {
            by_folder(&con, pod)?
        };
        let Some(start) = start else {
            return Ok(None);
        };
        let tip = live_tip(&con, start)?;
        Ok(Some(Info {
            sid: tip.str("id").to_owned(),
            title: tip.str("title").to_owned(),
            active: tip
                .secs("last_activity_at")
                .or_else(|| tip.secs("started_at")),
            // Hermes deletes a chat with no messages when it exits: nothing to resume
            empty: tip.num("message_count") == 0,
            ..Info::default()
        }))
    }

    fn resume_argv(&self, name: &str, args: &[String], info: &Info) -> Vec<String> {
        let mut out = vec![name.to_owned()];
        // the only positional is the `chat` subcommand, whose flags follow it: keep it
        out.extend(self.0.clean(args, &HashSet::new(), Positionals::Keep));
        if !info.empty {
            out.extend(["--resume".to_owned(), info.sid.clone()]);
        }
        out
    }
}
