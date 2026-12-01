//! Codex: threads in the highest-numbered `<home>/state_*.sqlite`, read-only.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::types::Value;
use rusqlite::{Connection, OpenFlags};

use super::{born_after, from_unix_ms, list, pick, unix_ms, Agent, Base, FindError, Info, PodView};
use crate::help::{self, Positionals};

pub(super) struct Codex(pub(super) Base);

impl Codex {
    pub(super) fn new(bin: &Path, state_dir: &Path) -> Codex {
        let mut b = Base::new("codex", bin, state_dir);
        b.drop = HashSet::from(["--last", "--all"]);
        b.ok = HashSet::from(["resume"]);
        b.home_env = Some("CODEX_HOME");
        b.home_dir = Some(".codex");
        Codex(b)
    }
}

/// One row of `threads`, by column name; the columns vary between codex versions.
#[derive(Clone)]
struct Thread(HashMap<String, Value>);

impl Thread {
    fn str(&self, k: &str) -> &str {
        match self.0.get(k) {
            Some(Value::Text(s)) => s,
            Some(Value::Blob(b)) => std::str::from_utf8(b).unwrap_or_default(),
            _ => "",
        }
    }

    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        reason = "f64 to i64 saturates, as Go's int64(f) did for a REAL column"
    )]
    fn num(&self, k: &str) -> i64 {
        match self.0.get(k) {
            Some(Value::Integer(i)) => *i,
            Some(Value::Real(f)) => *f as i64,
            _ => 0,
        }
    }

    /// `<col>_ms`, or `<col>` in seconds when the ms column is missing or zero.
    fn ms(&self, col: &str) -> i64 {
        match self.num(&format!("{col}_ms")) {
            0 => self.num(col).saturating_mul(1000),
            ms => ms,
        }
    }
}

/// The first run of digits in the file name, 0 if none.
fn version(path: &Path) -> u64 {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let digits = name.trim_start_matches(|c: char| !c.is_ascii_digit());
    let end = digits
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(digits.len());
    digits[..end].parse().unwrap_or(0)
}

/// The `state_*.sqlite` with the highest number; the first of equals.
fn newest_db(home: &Path) -> Option<PathBuf> {
    let mut best: Option<PathBuf> = None;
    for db in list(home, |n| {
        n.strip_prefix("state_")
            .is_some_and(|r| r.ends_with(".sqlite"))
    }) {
        if best.as_ref().is_none_or(|b| version(&db) > version(b)) {
            best = Some(db);
        }
    }
    best
}

fn store(e: &rusqlite::Error) -> FindError {
    FindError::Store(e.to_string())
}

fn threads(db: &Path, cwd: &str, recorded: &str) -> Result<Vec<Thread>, FindError> {
    // A plain path with only READ_ONLY (no URI flag): a folder named with ?, # or % still opens.
    let con =
        Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| store(&e))?;
    con.busy_timeout(Duration::from_secs(5))
        .map_err(|e| store(&e))?;
    let mut stmt = con
        .prepare("SELECT * FROM threads WHERE archived = 0 AND (cwd = ?1 OR id = ?2)")
        .map_err(|e| store(&e))?;
    let cols: Vec<String> = stmt.column_names().map(str::to_owned).collect();
    let rows = stmt
        .query_map([cwd, recorded], |row| {
            cols.iter()
                .enumerate()
                .map(|(i, c)| Ok((c.clone(), row.get::<_, Value>(i)?)))
                .collect::<rusqlite::Result<HashMap<_, _>>>()
                .map(Thread)
        })
        .map_err(|e| store(&e))?;
    rows.collect::<rusqlite::Result<_>>().map_err(|e| store(&e))
}

impl Agent for Codex {
    fn base(&self) -> &Base {
        &self.0
    }

    fn recorded_id(&self, args: &[String]) -> Option<String> {
        let pos = help::positionals(args, &self.0.help(&[]).flags);
        match pos.as_slice() {
            [cmd, id, ..] if cmd == "resume" => Some(id.clone()),
            _ => None,
        }
    }

    /// `codex resume --last` (or the picker, `codex resume`) names no session.
    fn resumes_unnamed(&self, args: &[String]) -> bool {
        let pos = help::positionals(args, &self.0.help(&[]).flags);
        matches!(pos.as_slice(), [cmd] if cmd == "resume")
    }

    fn find(&self, pod: &PodView) -> Result<Option<Info>, FindError> {
        let Some(home) = self.0.home_of(pod) else {
            return Ok(None);
        };
        // shortcut: a home that cannot be listed (not NotFound) is an Io error; Go said "none".
        if let Err(e) = std::fs::read_dir(&home) {
            return if e.kind() == io::ErrorKind::NotFound {
                Ok(None)
            } else {
                Err(e.into())
            };
        }
        let Some(db) = newest_db(&home) else {
            return Ok(None);
        };
        let recorded = pod.recorded_id();
        let rows = threads(&db, &pod.cwd, recorded)?;
        let start = unix_ms(born_after(pod.started));
        let mut fresh = Vec::new();
        let mut rec = None;
        for r in rows {
            if r.str("cwd") == pod.cwd && r.ms("created_at") >= start && r.str("source") != "exec" {
                fresh.push(r.clone());
            }
            if !recorded.is_empty() && rec.is_none() && r.str("id") == recorded {
                rec = Some(r);
            }
        }
        let Some(r) = pick(
            fresh,
            rec,
            pod,
            |t| t.str("id"),
            |t| Some(from_unix_ms(t.ms("created_at"))),
            "codex",
        )?
        else {
            return Ok(None);
        };
        let title = match r.str("title") {
            "" => r.str("first_user_message"),
            t => t,
        };
        Ok(Some(Info {
            sid: r.str("id").to_owned(),
            title: title.chars().take(60).collect(),
            active: Some(from_unix_ms(r.ms("updated_at"))),
            ..Info::default()
        }))
    }

    fn resume_argv(&self, name: &str, args: &[String], info: &Info) -> Vec<String> {
        let flags = self.0.help(&[]).flags;
        let rflags = self.0.help(&["resume"]).flags;
        // `resume` does not take a flag its own help does not list.
        let extra: HashSet<&str> = if rflags.is_empty() {
            HashSet::new()
        } else {
            flags
                .keys()
                .filter(|f| !rflags.contains_key(*f))
                .map(String::as_str)
                .collect()
        };
        let mut out = vec![name.to_owned(), "resume".to_owned(), info.sid.clone()];
        out.extend(self.0.clean(args, &extra, Positionals::Drop));
        out
    }
}
