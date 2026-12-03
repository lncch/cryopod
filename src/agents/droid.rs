//! Factory droid: sessions are `<home>/sessions/<folder>/<id>.jsonl` (`<home>` =
//! `$FACTORY_HOME_OVERRIDE` or `$HOME`, then `.factory`), first line `session_start` with the
//! id, cwd and, for a sub-agent, its calling session. The TUI writes that line when it opens,
//! and the file holds no creation time, so a session's birth is the file's birth time (none
//! from the OS: refuse). `/new`, `/fork` or `/sessions` switch sessions inside one process, so
//! the one session born in the pod's folder after it started is taken through `pick`, and a
//! new child session or an older session written since then refuses.

use std::collections::HashSet;
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;

use super::{
    born_after, elsewhere_flags, has_flag, is_uuid, list, named, pick, Agent, Base, FindError,
    Info, Named, PodView,
};
use crate::help::{self, Positionals};

/// The root options of the shipped bundle (1.24.0), as a commander help text; `--help` hides
/// some, so it is not run. `resume` and the hidden default `tui` open the TUI.
const FLAGS: &str = "Options:
  --settings <path>
  --append-system-prompt <text>
  --append-system-prompt-file <path>
  -r, --resume [sessionId]
  --fork <sessionId>
  --cwd <path>
  -w, --worktree [name]
  --worktree-dir <path>
  --auto <level>
  --tui <display>

Commands:
  resume
  tui
  exec
  daemon
  search
  find
  update
  mcp
  plugin
  computer
  doctor
  pull-request
  wiki-read
  wiki-search
  wiki-upload
  record-triage-input
  statusline-probe
  session-index-refresh
  rules
  help
";

const RESUME: [&str; 2] = ["-r", "--resume"];

pub(super) struct Droid {
    pub(super) base: Base,
    /// When a file was created; a test seam, the file system's birth time otherwise.
    pub(super) born: fn(&Path) -> Option<SystemTime>,
}

pub(super) fn birth_time(p: &Path) -> Option<SystemTime> {
    fs::metadata(p).and_then(|m| m.created()).ok()
}

impl Droid {
    pub(super) fn new(bin: &Path, state_dir: &Path) -> Droid {
        let mut b = Base::new("droid", bin, state_dir);
        b.drop = HashSet::from(["-r", "--resume", "--fork", "--last"]);
        b.oneshot = HashSet::from(["-h", "--help", "-v", "--version"]);
        b.ok = HashSet::from(["resume", "tui"]);
        b.load = Box::new(|_| help::parse(FLAGS, "droid"));
        Droid {
            base: b,
            born: birth_time,
        }
    }

    /// The words that are not flags, before `--` (after it everything is a prompt).
    fn words(&self, args: &[String]) -> Vec<String> {
        help::positionals(super::before_dashes(args), &self.base.help(&[]).flags)
    }

    /// The session `args` resume and whether they resume one at all: `--resume [id]` or
    /// `droid resume [id]`, a session link naming its id. `--last` or no id picks one.
    fn resume(&self, args: &[String]) -> (Option<String>, bool) {
        if forks(args) {
            return (None, false);
        }
        let words = self.words(args);
        let sub = words.first().is_some_and(|w| w == "resume");
        let named_by = if sub {
            match (words.get(1), named(args, &RESUME)) {
                (Some(v), Named::Absent) => Named::Id(v.as_str()),
                _ => Named::Unnamed,
            }
        } else {
            named(args, &RESUME)
        };
        let last = has_flag(args, &["--last"]);
        match named_by {
            Named::Absent => (None, false),
            Named::Id(v) if !last => {
                let id = v
                    .rsplit_once("/sessions/")
                    .map_or(v, |(_, id)| id.trim_end_matches('/'));
                (is_uuid(id).then(|| id.to_owned()), true)
            }
            _ => (None, true),
        }
    }
}

/// `--fork <id>`, or `droid resume <id> --fork`: a new session, born after the pod.
fn forks(args: &[String]) -> bool {
    has_flag(args, &["--fork"])
}

/// The folder droid files `cwd`'s sessions under: its real path with each run of `/` as `-`,
/// trimmed, after a leading `-`.
pub(super) fn folder(cwd: &str) -> String {
    let real =
        fs::canonicalize(cwd).map_or_else(|_| cwd.to_owned(), |p| p.to_string_lossy().into_owned());
    let mut out = String::from("-");
    let mut slash = false;
    for c in real
        .trim_end_matches(['/', '\\'])
        .trim_start_matches('/')
        .chars()
    {
        if c == '/' {
            if !slash {
                out.push('-');
            }
            slash = true;
        } else {
            out.push(c);
            slash = false;
        }
    }
    out
}

/// `$FACTORY_HOME_OVERRIDE/.factory`, else `$HOME/.factory`.
fn factory_home() -> Option<PathBuf> {
    let base = env::var_os("FACTORY_HOME_OVERRIDE")
        .filter(|v| !v.is_empty())
        .or_else(|| env::var_os("HOME").filter(|v| !v.is_empty()))?;
    Some(Path::new(&base).join(".factory"))
}

#[derive(Clone)]
struct Session {
    id: String,
    title: String,
    born: Option<SystemTime>,
    written: Option<SystemTime>,
    /// A fork, handoff or compression child: it names the session it came from.
    child: bool,
    empty: bool,
}

/// The session in `path`: its start line and whether any line follows it. `None` when the
/// file cannot be read or its first line is not a session start.
fn read_session(path: &Path) -> Option<(Value, bool)> {
    let mut r = BufReader::new(fs::File::open(path).ok()?);
    let mut first = Vec::new();
    r.read_until(b'\n', &mut first).ok()?;
    let start: Value = serde_json::from_slice(&first).ok()?;
    if start.get("type").and_then(Value::as_str) != Some("session_start") {
        return None;
    }
    let mut rest = Vec::new();
    r.read_to_end(&mut rest).ok()?;
    Some((start, rest.iter().all(u8::is_ascii_whitespace)))
}

impl Agent for Droid {
    fn base(&self) -> &Base {
        &self.base
    }

    fn home(&self) -> Option<PathBuf> {
        factory_home()
    }

    fn recorded_id(&self, args: &[String]) -> Option<String> {
        self.resume(args).0
    }

    fn resumes_unnamed(&self, args: &[String]) -> bool {
        let (id, resumes) = self.resume(args);
        resumes && id.is_none()
    }

    fn find(&self, pod: &PodView) -> Result<Option<Info>, FindError> {
        if has_flag(&pod.args, elsewhere_flags("droid")) {
            return Ok(None);
        }
        let Some(home) = pod.home.clone().or_else(factory_home) else {
            return Ok(None);
        };
        let dir = home.join("sessions").join(folder(&pod.cwd));
        let floor = born_after(pod.started);
        let mut all = Vec::new();
        for path in list(&dir, |n| {
            Path::new(n).extension().is_some_and(|e| e == "jsonl")
        }) {
            let born = (self.born)(&path);
            let new = born.is_none_or(|t| t >= floor);
            let id = path
                .file_stem()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_owned();
            let Some((start, empty)) = read_session(&path) else {
                if new {
                    return Err(FindError::Ambiguous(format!(
                        "droid session file {id} cannot be read; cryopod will not guess"
                    )));
                }
                continue;
            };
            let s = |k: &str| start.get(k).and_then(Value::as_str).unwrap_or_default();
            // another folder with the same name (`/a-b` and `/a/b`), or a sub-agent's session
            if s("id") != id || s("cwd") != pod.cwd || !s("callingSessionId").is_empty() {
                continue;
            }
            all.push(Session {
                title: s("title").to_owned(),
                child: !s("parent").is_empty(),
                written: fs::metadata(&path).and_then(|m| m.modified()).ok(),
                born,
                empty,
                id,
            });
        }
        let recorded = pod.recorded_id();
        let is_new = |x: &Session| x.born.is_some_and(|t| t >= floor);
        if let Some(old) = all
            .iter()
            .find(|x| !is_new(x) && x.written.is_some_and(|t| t >= floor) && x.id != recorded)
        {
            return Err(FindError::Ambiguous(format!(
                "droid session {} in this folder was written since this pod started (/sessions, or another droid); cryopod cannot tell which session this pod has open",
                old.id
            )));
        }
        // A new child (a /fork, /compress or /handoff) moved the chat; only a pod started with
        // --fork owns one.
        if !forks(&pod.args) {
            if let Some(c) = all
                .iter()
                .find(|x| is_new(x) && x.child && x.id != recorded)
            {
                return Err(FindError::Ambiguous(format!(
                    "droid session {} was forked off in this folder since this pod started; cryopod cannot tell which session this pod has open",
                    c.id
                )));
            }
        }
        let rec = all
            .iter()
            .find(|x| !recorded.is_empty() && x.id == recorded)
            .cloned();
        let fresh = all.iter().filter(|x| is_new(x)).cloned().collect();
        let Some(x) = pick(fresh, rec, pod, |x| &x.id, |x| x.born, "droid")? else {
            return Ok(None);
        };
        Ok(Some(Info {
            active: x.written.or(x.born),
            sid: x.id,
            title: x.title,
            empty: x.empty,
            ..Info::default()
        }))
    }

    fn resume_argv(&self, name: &str, args: &[String], info: &Info) -> Vec<String> {
        let mut out = vec![name.to_owned()];
        // positionals are `resume`, its id or the first prompt: never send a prompt twice
        out.extend(self.base.clean(args, &HashSet::new(), Positionals::Drop));
        if !info.empty {
            out.extend(["--resume".to_owned(), info.sid.clone()]);
        }
        out
    }
}
