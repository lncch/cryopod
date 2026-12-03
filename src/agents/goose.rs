//! Goose (Block): sessions in `<data>/sessions/sessions.db` (table `sessions`, read-only), one
//! row per chat with its `working_dir`, made when `goose session` starts. Nothing maps a goose
//! process to its session, and `/new` moves the running chat to a new row, so the session
//! born in the pod's folder after it started is taken through `pick`: a second one (a `/new`,
//! another goose here) refuses.

use std::collections::HashSet;
use std::env;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use time::{Date, Month, PrimitiveDateTime, Time};

use super::{
    born_after, has_flag, named, open_ro, pick, rows, Agent, Base, FindError, Info, Named, PodView,
    Row,
};
use crate::help::{self, Positionals};

/// The value flags of `goose session`, from `crates/goose-cli/src/cli.rs` (`Identifier`,
/// `SessionOptions`, `ExtensionOptions`, `ModelOptions`). The flags live on the subcommand, so
/// the root `--help` does not list them; it is not run.
const FLAGS: &str = "Options:
  -n, --name <NAME>
  --session-id <SESSION_ID>
  --id <SESSION_ID>
  --path <PATH>
  --system <TEXT>
  --max-tool-repetitions <NUMBER>
  --max-turns <NUMBER>
  --container <CONTAINER_ID>
  --with-extension <COMMAND>
  --with-streamable-http-extension <URL>
  --with-builtin <NAME>
  --provider <PROVIDER>
  --model <MODEL>
";

pub(super) struct Goose(pub(super) Base);

impl Goose {
    pub(super) fn new(bin: &Path, state_dir: &Path) -> Goose {
        let mut b = Base::new("goose", bin, state_dir);
        b.drop = HashSet::from([
            "-r",
            "--resume",
            "--session-id",
            "--id",
            "-n",
            "--name",
            "--path",
            "--fork",
            "--edit",
            "--history",
        ]);
        b.oneshot = HashSet::from(["-h", "--help", "-V", "--version"]);
        b.load = Box::new(|_| help::parse(FLAGS, "goose"));
        Goose(b)
    }
}

const RESUME: [&str; 2] = ["-r", "--resume"];
const ID: [&str; 2] = ["--session-id", "--id"];

/// Goose's data folder (`paths.rs`): an absolute `GOOSE_PATH_ROOT` holds `data/`; else the
/// XDG data home (etcetera's Xdg strategy, also on macOS), whose relative value is ignored.
fn data_dir() -> Option<PathBuf> {
    let abs = |k: &str| {
        env::var_os(k)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    if let Some(root) = abs("GOOSE_PATH_ROOT") {
        return Some(root.join("data"));
    }
    if let Some(xdg) = abs("XDG_DATA_HOME") {
        return Some(xdg.join("goose"));
    }
    let home = env::var_os("HOME").filter(|h| !h.is_empty())?;
    Some(Path::new(&home).join(".local/share/goose"))
}

/// SQLite's `CURRENT_TIMESTAMP` text, `YYYY-MM-DD HH:MM:SS` in UTC (a `T`, fractional seconds
/// and a zero offset are accepted too); `None` for anything else.
fn sql_time(s: &str) -> Option<SystemTime> {
    let (head, rest) = (s.get(..19)?, &s[19..]);
    let rest = rest
        .strip_prefix('.')
        .map_or(rest, |r| r.trim_start_matches(|c: char| c.is_ascii_digit()));
    if !matches!(rest, "" | "Z" | "+00:00") {
        return None;
    }
    let b = head.as_bytes();
    let sep_ok = b[4] == b'-'
        && b[7] == b'-'
        && matches!(b[10], b' ' | b'T')
        && b[13] == b':'
        && b[16] == b':';
    if !sep_ok {
        return None;
    }
    let n = |r: std::ops::Range<usize>| head.get(r)?.parse::<u16>().ok();
    let date = Date::from_calendar_date(
        i32::from(n(0..4)?),
        Month::try_from(u8::try_from(n(5..7)?).ok()?).ok()?,
        u8::try_from(n(8..10)?).ok()?,
    )
    .ok()?;
    let time = Time::from_hms(
        u8::try_from(n(11..13)?).ok()?,
        u8::try_from(n(14..16)?).ok()?,
        u8::try_from(n(17..19)?).ok()?,
    )
    .ok()?;
    Some(PrimitiveDateTime::new(date, time).assume_utc().into())
}

/// The session id `args` resume, and whether they resume without one: only `--resume`
/// together with one `--session-id` names a session; `--name`, `--path` and a bare
/// `--resume` pick one by name or as the newest anywhere. A `--fork` copies the session into a
/// new one, which the folder rule finds.
fn resume(args: &[String]) -> (Option<String>, bool) {
    let resumes = has_flag(args, &RESUME);
    if !resumes || has_flag(args, &["--fork"]) {
        return (None, false);
    }
    let by_name = has_flag(args, &["-n", "--name", "--path"]);
    match (named(args, &ID), named(args, &RESUME)) {
        // `-r` is a switch: a value written to it (`--resume=x`) is not goose's
        (Named::Id(id), Named::Unnamed) if !by_name => (Some(id.to_owned()), false),
        _ => (None, true),
    }
}

impl Agent for Goose {
    fn base(&self) -> &Base {
        &self.0
    }

    fn home(&self) -> Option<PathBuf> {
        data_dir()
    }

    /// Bare `goose` and `goose session` (alias `s`) start a chat; `goose run` and the
    /// `session` subcommands (`list`, `remove`, ...) do not.
    fn interactive(&self, args: &[String]) -> bool {
        if !self.0.interactive(args) {
            return false;
        }
        let words = help::positionals(args, &self.0.help(&[]).flags);
        match words.as_slice() {
            [] => true,
            [s] => s == "session" || s == "s",
            _ => false,
        }
    }

    fn recorded_id(&self, args: &[String]) -> Option<String> {
        resume(args).0
    }

    fn resumes_unnamed(&self, args: &[String]) -> bool {
        resume(args).1
    }

    fn find(&self, pod: &PodView) -> Result<Option<Info>, FindError> {
        let Some(home) = pod.home.clone().or_else(data_dir) else {
            return Ok(None);
        };
        let db = home.join("sessions").join("sessions.db");
        if !db.is_file() {
            return Ok(None);
        }
        let con = open_ro(&db)?;
        // Only interactive chats: sub-agents (`sub_agent`, with a parent), scheduled, hidden
        // (`--no-session`, internal) and recipe runs are never the pod's.
        let chat = |r: &Row| {
            r.str("session_type") == "user"
                && r.str("parent_session_id").is_empty()
                && r.is_null("recipe_json")
        };
        let floor = born_after(pod.started);
        let born = |r: &Row| sql_time(r.str("created_at"));
        let recorded = pod.recorded_id();
        let rec = if recorded.is_empty() {
            None
        } else {
            rows(&con, "SELECT * FROM sessions WHERE id = ?1", [recorded])?.pop()
        };
        // `/new` stores the next session under the old session's folder, which is not the
        // pod's when the pod resumed a session made elsewhere: search that folder too.
        // A folderless one (empty, or NULL in an old database) matches every folderless row:
        // a newer one may be its `/new`, so the pod refuses.
        let rec_dir = rec
            .as_ref()
            .map_or(pod.cwd.as_str(), |r| r.str("working_dir"));
        let fresh = rows(
            &con,
            "SELECT * FROM sessions WHERE working_dir = ?1 OR working_dir = ?2 \
             OR (?2 = '' AND working_dir IS NULL)",
            [pod.cwd.as_str(), rec_dir],
        )?
        .into_iter()
        .filter(|r| chat(r) && born(r).is_some_and(|t| t >= floor))
        .collect();
        let Some(s) = pick(fresh, rec, pod, |r| r.str("id"), born, "goose")? else {
            return Ok(None);
        };
        let sid = s.str("id").to_owned();
        let count = rows(
            &con,
            "SELECT COUNT(*) AS n FROM messages WHERE session_id = ?1",
            [&sid],
        )?;
        let Some(n) = count.first().map(|r| r.num("n")) else {
            return Ok(None);
        };
        Ok(Some(Info {
            title: s.str("name").to_owned(),
            active: sql_time(s.str("updated_at")).or_else(|| born(&s)),
            empty: n == 0,
            sid,
            ..Info::default()
        }))
    }

    fn resume_argv(&self, name: &str, args: &[String], info: &Info) -> Vec<String> {
        let mut out = vec![name.to_owned(), "session".to_owned()];
        // the only positional is `session` (or `s`), written above
        out.extend(self.0.clean(args, &HashSet::new(), Positionals::Drop));
        if !info.empty {
            out.extend([
                "--resume".to_owned(),
                "--session-id".to_owned(),
                info.sid.clone(),
            ]);
        }
        out
    }
}
