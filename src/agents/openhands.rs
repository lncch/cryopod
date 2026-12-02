//! The openhands CLI: each conversation is `<home>/<hex id>/` with `base_state.json` (its
//! `workspace.working_dir` and `execution_status`, rewritten on every change) and
//! `events/event-NNNNN-*.json`, one file per event, written once. Nothing is written before
//! the first message, nothing maps a process to its conversation, and `/new` or `/history`
//! switch conversations inside one process. So the one conversation born in the pod's folder
//! after it started is taken through `pick` (born = when its first event file was written),
//! and an older conversation touched since then, or a new folder with no state, refuses.

use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;

use super::{
    after_first_key, born_after, has_flag, list, named, pick, Agent, Base, FindError, Info, Named,
    PodView,
};
use crate::help::{self, Positionals};

/// The root flags from `argparsers/main_parser.py` and `argparsers/util.py`, as a help text
/// (argparse's own help has no `<...>`, so it is not run).
const FLAGS: &str = "Options:
  -t, --task <TASK>
  -f, --file <FILE>
  --resume [RESUME]

Commands:
  acp
  serve
  web
  mcp
  cloud
  login
  logout
  view
";

const RESUME: [&str; 1] = ["--resume"];

/// Every root long flag (`main_parser.py`, `util.py`), to spot argparse abbreviations.
const LONG: [&str; 13] = [
    "--help",
    "--version",
    "--task",
    "--file",
    "--resume",
    "--last",
    "--headless",
    "--json",
    "--always-approve",
    "--yolo",
    "--llm-approve",
    "--exit-without-confirmation",
    "--override-with-envs",
];

/// A long flag argparse would expand (`--tas` for `--task`), which the flag table cannot read.
fn abbreviated(args: &[String]) -> bool {
    super::before_dashes(args).iter().any(|a| {
        let name = super::flag_name(a);
        name.len() > 2
            && name.starts_with("--")
            && !LONG.contains(&name)
            && LONG.iter().any(|l| l.starts_with(name))
    })
}

pub(super) struct OpenHands(pub(super) Base);

impl OpenHands {
    pub(super) fn new(bin: &Path, state_dir: &Path) -> OpenHands {
        let mut b = Base::new("openhands", bin, state_dir);
        b.drop = HashSet::from([
            "--resume",
            "--last",
            "-t",
            "--task",
            "-f",
            "--file",
            "--headless",
            "--json",
        ]);
        b.oneshot = HashSet::from(["-h", "--help", "-v", "--version", "--headless"]);
        b.load = Box::new(|_| help::parse(FLAGS, "openhands"));
        OpenHands(b)
    }
}

/// The id as the conversation's folder names it: Python's `uuid.UUID(v).hex`.
fn hex_id(v: &str) -> Option<String> {
    let v = v.strip_prefix("urn:uuid:").unwrap_or(v);
    let v = v
        .strip_prefix('{')
        .and_then(|r| r.strip_suffix('}'))
        .unwrap_or(v);
    let hex: String = v
        .chars()
        .filter(|&c| c != '-')
        .collect::<String>()
        .to_ascii_lowercase();
    (hex.len() == 32 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hex)
}

/// `OPENHANDS_CONVERSATIONS_DIR`, else `$OPENHANDS_PERSISTENCE_DIR/conversations`, else
/// `~/.openhands/conversations` (`locations.py`).
fn conversations_dir() -> Option<PathBuf> {
    let set = |k: &str| env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(d) = set("OPENHANDS_CONVERSATIONS_DIR") {
        return Some(d);
    }
    let base = set("OPENHANDS_PERSISTENCE_DIR").or_else(|| {
        env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(|h| Path::new(&h).join(".openhands"))
    })?;
    Some(base.join("conversations"))
}

fn mtime(p: &Path) -> Option<SystemTime> {
    fs::metadata(p).and_then(|m| m.modified()).ok()
}

#[derive(Clone)]
struct Conv {
    id: String,
    status: String,
    /// When its first event was written.
    born: Option<SystemTime>,
    /// When its state was last written.
    updated: Option<SystemTime>,
}

/// The conversations in this folder; a new one that cannot be placed refuses.
fn read_convs(home: &Path, pod: &PodView, floor: SystemTime) -> Result<Vec<Conv>, FindError> {
    let recent = |t: Option<SystemTime>| t.is_none_or(|t| t >= floor);
    let mut convs = Vec::new();
    for dir in list(home, |n| hex_id(n).is_some_and(|h| h == n)) {
        let id = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_owned();
        let state_file = dir.join("base_state.json");
        let Some(state) = fs::read(&state_file)
            .ok()
            .and_then(|d| serde_json::from_slice::<Value>(&d).ok())
        else {
            // a new folder with no state yet (`/new`) may be this pod's open conversation
            if recent(mtime(&dir)) {
                return Err(FindError::Ambiguous(format!(
                    "openhands conversation {id} has no readable state yet; cryopod will not guess"
                )));
            }
            continue;
        };
        let cwd = state
            .pointer("/workspace/working_dir")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if cwd != pod.cwd {
            continue;
        }
        let born = list(&dir.join("events"), |n| {
            n.starts_with("event-") && Path::new(n).extension().is_some_and(|e| e == "json")
        })
        .first()
        .and_then(|p| mtime(p));
        let updated = mtime(&state_file);
        if born.is_none() && recent(updated) {
            return Err(FindError::Ambiguous(format!(
                "openhands conversation {id} is being written; cryopod will not guess"
            )));
        }
        convs.push(Conv {
            id,
            status: state
                .get("execution_status")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            born,
            updated,
        });
    }
    Ok(convs)
}

impl Agent for OpenHands {
    fn base(&self) -> &Base {
        &self.0
    }

    fn home(&self) -> Option<PathBuf> {
        conversations_dir()
    }

    /// A bare `--resume` lists conversations and exits, as does `--last` without `--resume`;
    /// a subcommand or `--headless` does not open the TUI. `-t`/`-f` alone do (queued).
    fn interactive(&self, args: &[String]) -> bool {
        let last = has_flag(args, &["--last"]);
        let ok = match named(args, &RESUME) {
            Named::Absent => !last,
            Named::Unnamed => last,
            Named::Id(_) => true,
        };
        ok && !abbreviated(args) && self.0.interactive(args)
    }

    /// `--last` wins over an id.
    fn recorded_id(&self, args: &[String]) -> Option<String> {
        if has_flag(args, &["--last"]) {
            return None;
        }
        match named(args, &RESUME) {
            Named::Id(v) => hex_id(v),
            _ => None,
        }
    }

    fn resumes_unnamed(&self, args: &[String]) -> bool {
        named(args, &RESUME) != Named::Absent && self.recorded_id(args).is_none()
    }

    fn find(&self, pod: &PodView) -> Result<Option<Info>, FindError> {
        let Some(home) = pod.home.clone().or_else(conversations_dir) else {
            return Ok(None);
        };
        let floor = born_after(pod.started);
        let recent = |t: Option<SystemTime>| t.is_none_or(|t| t >= floor);
        let convs = read_convs(&home, pod, floor)?;
        let recorded = pod.recorded_id();
        let is_new = |c: &Conv| c.born.is_some_and(|t| t >= floor);
        if let Some(old) = convs
            .iter()
            .find(|c| !is_new(c) && c.born.is_some() && recent(c.updated) && c.id != recorded)
        {
            return Err(FindError::Ambiguous(format!(
                "openhands conversation {} in this folder was opened since this pod started (/history, or another openhands); cryopod cannot tell which one this pod has open",
                old.id
            )));
        }
        let rec = convs
            .iter()
            .find(|c| !recorded.is_empty() && c.id == recorded)
            .cloned();
        // written on the first message: one from before the pod's first key (or `-t`/`-f`) is another run's
        let since = has_flag(&pod.args, &["-t", "--task", "-f", "--file"])
            .then(|| born_after(pod.started))
            .or_else(|| pod.prompt_floor());
        let fresh = after_first_key(
            &convs,
            pod,
            since,
            |c| &c.id,
            |c| c.born,
            |c| c.updated,
            "openhands",
        )?;
        let Some(c) = pick(fresh, rec, pod, |c| &c.id, |c| c.born, "openhands")? else {
            return Ok(None);
        };
        let (busy_known, busy) = match c.status.as_str() {
            "running" | "waiting_for_confirmation" => (true, true),
            "idle" | "finished" | "paused" | "error" | "stuck" => (true, false),
            _ => (false, false),
        };
        let pinned = c.status == "waiting_for_confirmation";
        Ok(Some(Info {
            sid: c.id,
            active: c.updated.or(c.born),
            busy_known,
            busy,
            pinned,
            pinned_why: if pinned {
                "openhands waits for you to approve an action; a thaw might run it unapproved"
                    .into()
            } else {
                String::new()
            },
            ..Info::default()
        }))
    }

    fn resume_argv(&self, name: &str, args: &[String], info: &Info) -> Vec<String> {
        let mut out = vec![name.to_owned()];
        out.extend(self.0.clean(args, &HashSet::new(), Positionals::Drop));
        out.extend(["--resume".to_owned(), info.sid.clone()]);
        out
    }
}
