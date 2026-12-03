//! Augment auggie (1.x): sessions are `<home>/sessions-v2/--<project>--/<id>.jsonl`, the
//! project being the git root of the working folder (or the folder), first line a `session`
//! header with the id, the ISO birth time and the project. A file is written only after the
//! first reply, nothing maps a process to its session, and `/new`, `/resume` or `/fork` switch
//! sessions inside one process. So the one session born in the project after the pod started
//! is taken through `pick` (every auggie pod in the project a rival), and a new child session
//! or an older session written since then refuses.

use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use super::{
    after_first_key, born_after, elsewhere_flags, has_flag, is_uuid, list, named, pick, scope,
    Agent, Base, FindError, Info, Named, PodView,
};
use crate::help::{self, Positionals};

/// The options of the 1.2.3 bundle's own parser (`auggie-v2.mjs`), as a help text.
const FLAGS: &str = "Options:
  --model <m>
  --system-prompt <text>
  --append-system-prompt <text>
  --session <id>
  --fork <id>
  --session-dir <dir>
  -w, --workspace-root <dir>
  --export <path>
  -e, --extension <x>
  --plugin-dir <dir>
  --skill <s>
  --rule <r>
  --rules <r>
  --prompt-template <t>
  --theme <t>
  --add-workspace <dir>
  --mcp-config <c>
  --permission <p>
  --remove-tool <t>
  --remove-tools <t>
  --mode <mode>
  --models <list>
  --tools <list>
  --thinking <level>
  --augment-cache-dir <dir>
  --login-url <url>
  --log-file <path>
  --log-level <level>
  --worktree [slug]
  --list-models [search]
  -ne, --no-extensions
  -ns, --no-skills
  -np, --no-prompt-templates
";

/// The subcommands auggie reads from the first word (`CYa`), before any option.
const COMMANDS: [&str; 24] = [
    "upgrade",
    "install",
    "remove",
    "uninstall",
    "update",
    "list",
    "config",
    "plugin",
    "cloud",
    "cosmos",
    "daemon",
    "mcp",
    "session",
    "auth",
    "token",
    "tokens",
    "command",
    "commands",
    "model",
    "models",
    "login",
    "logout",
    "git-credential-helper",
    "help",
];

const SESSION: [&str; 1] = ["--session"];
const UNNAMED: [&str; 4] = ["-c", "--continue", "-r", "--resume"];

/// The second field says when a file was created: a test seam, the file system's birth time
/// otherwise.
pub(super) struct Auggie(pub(super) Base, pub(super) fn(&Path) -> Option<SystemTime>);

impl Auggie {
    pub(super) fn new(bin: &Path, state_dir: &Path) -> Auggie {
        let mut b = Base::new("auggie", bin, state_dir);
        b.drop = HashSet::from([
            "--session",
            "-c",
            "--continue",
            "-r",
            "--resume",
            "--fork",
            "-p",
            "--print",
        ]);
        b.oneshot = HashSet::from([
            "-h",
            "--help",
            "-v",
            "--version",
            "-p",
            "--print",
            "--mode",
            "--acp",
            "--mcp",
            "--list-models",
            "--list-models-json",
            "--export",
            "--check-startup",
            "--check-indexing-worker",
        ]);
        b.load = Box::new(|_| help::parse(FLAGS, "auggie"));
        Auggie(b, super::droid::birth_time)
    }
}

/// Auggie's folder for a project: one leading `/` dropped, each `/`, `\` and `:` as `-`,
/// inside `--...--`.
pub(super) fn folder(proj: &str) -> String {
    let p = proj
        .strip_prefix('/')
        .or_else(|| proj.strip_prefix('\\'))
        .unwrap_or(proj);
    let body: String = p
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':') {
                '-'
            } else {
                c
            }
        })
        .collect();
    format!("--{body}--")
}

/// `$AUGGIE_CODING_AGENT_DIR`, else `$AUGMENT_CACHE_DIR` (`~` expanded), else `~/.augment`.
fn augment_home() -> Option<PathBuf> {
    let set = |k: &str| env::var_os(k).filter(|v| !v.is_empty());
    if let Some(d) = set("AUGGIE_CODING_AGENT_DIR") {
        return Some(PathBuf::from(d));
    }
    let home = set("HOME").map(PathBuf::from);
    if let Some(d) = set("AUGMENT_CACHE_DIR") {
        let d = d.to_string_lossy().into_owned();
        return Some(match d.strip_prefix("~/") {
            Some(rest) => home?.join(rest),
            None if d == "~" => home?,
            None => PathBuf::from(d),
        });
    }
    Some(home?.join(".augment"))
}

#[derive(Clone)]
struct Session {
    id: String,
    born: Option<SystemTime>,
    written: Option<SystemTime>,
    /// When the file was created: after the first reply, later than the header's start time.
    filed: Option<SystemTime>,
    /// A fork or a `/new` child: its header names the file it came from.
    child: bool,
    messages: usize,
    queued: bool,
}

/// The header and what follows it in a session file; `None` when unreadable.
fn read_session(path: &Path) -> Option<(Value, usize, bool)> {
    let text = fs::read_to_string(path).ok()?;
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let head: Value = serde_json::from_str(lines.next()?).ok()?;
    if head.get("type").and_then(Value::as_str) != Some("session") {
        return None;
    }
    let (mut messages, mut queued) = (0, false);
    for l in lines {
        // a line cryopod cannot read may be a message: count it as one
        match serde_json::from_str::<Value>(l)
            .ok()
            .as_ref()
            .and_then(|v| v.get("type"))
            .and_then(Value::as_str)
        {
            Some("queue_state") => queued = true,
            Some("message") | None => messages += 1,
            Some(_) => {}
        }
    }
    Some((head, messages, queued))
}

impl Auggie {
    /// The project's session files. One that cannot be read and may be new refuses.
    fn sessions(
        &self,
        dir: &Path,
        proj: &str,
        floor: SystemTime,
    ) -> Result<Vec<Session>, FindError> {
        let mut all = Vec::new();
        for path in list(dir, |n| {
            Path::new(n).extension().is_some_and(|e| e == "jsonl")
        }) {
            let id = path
                .file_stem()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_owned();
            let written = fs::metadata(&path).and_then(|m| m.modified()).ok();
            let Some((head, messages, queued)) = read_session(&path) else {
                if written.is_none_or(|t| t >= floor) {
                    return Err(FindError::Ambiguous(format!(
                        "auggie session file {id} cannot be read; cryopod will not guess"
                    )));
                }
                continue;
            };
            let s = |k: &str| head.get(k).and_then(Value::as_str).unwrap_or_default();
            if s("id") != id || s("cwd") != proj {
                continue;
            }
            all.push(Session {
                born: OffsetDateTime::parse(s("timestamp"), &Rfc3339)
                    .ok()
                    .map(SystemTime::from),
                child: !s("parentSession").is_empty(),
                filed: (self.1)(&path),
                written,
                messages,
                queued,
                id,
            });
        }
        Ok(all)
    }
}

impl Agent for Auggie {
    fn base(&self) -> &Base {
        &self.0
    }

    fn home(&self) -> Option<PathBuf> {
        augment_home()
    }

    /// The first word may be a subcommand; any other words are a first prompt.
    fn interactive(&self, args: &[String]) -> bool {
        let sub = args.first().is_some_and(|a| COMMANDS.contains(&a.as_str()));
        !sub && self.0.interactive(args)
    }

    /// `--session` names a session exactly only by its full id: a prefix takes the newest
    /// match, a path names a file.
    fn recorded_id(&self, args: &[String]) -> Option<String> {
        // `--fork` makes a new session (with `--session` auggie stops): the folder rule finds it
        if has_flag(args, &["--fork"]) {
            return None;
        }
        match named(args, &SESSION) {
            Named::Id(v) if is_uuid(v) && !has_flag(args, &UNNAMED) => Some(v.to_owned()),
            _ => None,
        }
    }

    fn resumes_unnamed(&self, args: &[String]) -> bool {
        let resumes = has_flag(args, &UNNAMED) || named(args, &SESSION) != Named::Absent;
        resumes && !has_flag(args, &["--fork"]) && self.recorded_id(args).is_none()
    }

    fn find(&self, pod: &PodView) -> Result<Option<Info>, FindError> {
        // another project or store, or no session kept at all
        if has_flag(&pod.args, elsewhere_flags("auggie")) || has_flag(&pod.args, &["--no-session"])
        {
            return Ok(None);
        }
        let Some(home) = pod.home.clone().or_else(augment_home) else {
            return Ok(None);
        };
        let proj = scope("auggie", &pod.cwd).to_string_lossy().into_owned();
        let dir = home.join("sessions-v2").join(folder(&proj));
        let floor = born_after(pod.started);
        let all = self.sessions(&dir, &proj, floor)?;
        let recorded = pod.recorded_id();
        let is_new = |x: &Session| x.born.is_some_and(|t| t >= floor);
        if let Some(old) = all
            .iter()
            .find(|x| !is_new(x) && x.written.is_some_and(|t| t >= floor) && x.id != recorded)
        {
            return Err(FindError::Ambiguous(format!(
                "auggie session {} in this project was written since this pod started (/resume, or another auggie); cryopod cannot tell which session this pod has open",
                old.id
            )));
        }
        if !has_flag(&pod.args, &["--fork"]) {
            if let Some(c) = all
                .iter()
                .find(|x| is_new(x) && x.child && x.id != recorded)
            {
                return Err(FindError::Ambiguous(format!(
                    "auggie session {} was forked off in this project since this pod started; cryopod cannot tell which session this pod has open",
                    c.id
                )));
            }
        }
        let rec = all
            .iter()
            .find(|x| !recorded.is_empty() && x.id == recorded)
            .cloned();
        // Written after the first reply: one from before the pod's first key is another run's.
        // A first prompt in the args counts from the start, and so does `--fork`, whose file
        // auggie writes when it starts (`forkFrom`).
        let prompt = !help::positionals(&pod.args, &self.0.help(&[]).flags).is_empty()
            || has_flag(&pod.args, &["--fork"]);
        let since = prompt
            .then(|| born_after(pod.started))
            .or_else(|| pod.prompt_floor());
        let fresh = after_first_key(
            &all,
            pod,
            since,
            |x| &x.id,
            // the header is stamped when auggie starts, the file is created after the first
            // reply: the later one says when the session first held a chat
            // only for a header from this run: an old file copied in has a new birth time
            |x| {
                if is_new(x) {
                    x.filed.max(x.born)
                } else {
                    x.born
                }
            },
            |x| x.written,
            "auggie",
        )?;
        let Some(x) = pick(fresh, rec, pod, |x| &x.id, |x| x.born, "auggie")? else {
            return Ok(None);
        };
        // no message line: empty, unless queued input waits (then cryopod cannot tell)
        if x.messages == 0 && x.queued {
            return Ok(None);
        }
        Ok(Some(Info {
            active: x.written.or(x.born),
            empty: x.messages == 0,
            sid: x.id,
            ..Info::default()
        }))
    }

    fn resume_argv(&self, name: &str, args: &[String], info: &Info) -> Vec<String> {
        let mut out = vec![name.to_owned()];
        // positionals are @files and a first prompt: never send a prompt twice
        out.extend(self.0.clean(args, &HashSet::new(), Positionals::Drop));
        if !info.empty {
            out.extend(["--session".to_owned(), info.sid.clone()]);
        }
        out
    }
}
