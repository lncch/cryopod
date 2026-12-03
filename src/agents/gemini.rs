//! Gemini: chat files under `<home>/tmp/<project>/chats`, the project folder in `.project_root`.

use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::de::DeserializeOwned;
use serde::Deserialize;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use super::{
    born_after, is_uuid, list, null_as_default, pick, Agent, Base, FindError, Info, PodView,
};
use crate::help::{self, Positionals};

pub(super) struct Gemini(pub(super) Base);

impl Gemini {
    pub(super) fn new(bin: &Path, state_dir: &Path) -> Gemini {
        let mut b = Base::new("gemini", bin, state_dir);
        b.drop = HashSet::from([
            "-r",
            "--resume",
            "--session-id",
            "--session-file",
            "-i",
            "--prompt-interactive",
        ]);
        b.oneshot.extend([
            "-p",
            "--prompt",
            "--list-sessions",
            "--delete-session",
            "-l",
            "--list-extensions",
        ]);
        b.home_env = Some("CRYOPOD_GEMINI_HOME");
        b.home_dir = Some(".gemini");
        Gemini(b)
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Head {
    #[serde(rename = "sessionId")]
    #[serde(deserialize_with = "null_as_default")]
    session_id: String,
    #[serde(rename = "startTime")]
    #[serde(deserialize_with = "null_as_default")]
    start_time: String,
    #[serde(deserialize_with = "null_as_default")]
    kind: String,
}

/// Parses a `.jsonl` file's first line, or a `.json` file whole (what follows is ignored).
fn read_head(path: &Path) -> Option<Head> {
    let f = fs::File::open(path).ok()?;
    if path.extension().is_some_and(|e| e == "jsonl") {
        let mut line = Vec::new();
        BufReader::new(f).read_until(b'\n', &mut line).ok()?;
        serde_json::from_slice(&line).ok()
    } else {
        first_value(BufReader::new(f))
    }
}

fn first_value<T: DeserializeOwned>(r: impl std::io::Read) -> Option<T> {
    serde_json::Deserializer::from_reader(r)
        .into_iter::<T>()
        .next()?
        .ok()
}

/// Whether Gemini's project folder `proj` holds the chats of `cwd`.
fn same_root(proj: &Path, cwd: &str) -> bool {
    fs::read_to_string(proj.join(".project_root")).is_ok_and(|t| t.trim() == cwd)
}

/// Go's glob `session-*.json*`.
fn is_chat_name(n: &str) -> bool {
    n.strip_prefix("session-")
        .is_some_and(|r| r.contains(".json"))
}

/// The chat files in the project's `chats` folder.
fn chat_files(proj: &Path) -> Vec<PathBuf> {
    list(&proj.join("chats"), is_chat_name)
}

#[derive(Clone)]
struct Session {
    sid: String,
    /// `None` when the file's start time did not parse: it never counts as new.
    start: Option<SystemTime>,
    active: SystemTime,
}

impl Agent for Gemini {
    fn base(&self) -> &Base {
        &self.0
    }

    fn interactive(&self, args: &[String]) -> bool {
        // A bare `gemini "question"` answers and exits.
        self.0.interactive(args) && help::positionals(args, &self.0.help(&[]).flags).is_empty()
    }

    fn recorded_id(&self, args: &[String]) -> Option<String> {
        for (i, a) in args.iter().enumerate() {
            let (name, val) = a.split_once('=').unwrap_or((a, ""));
            if matches!(name, "-r" | "--resume" | "--session-id") {
                let val = if val.is_empty() {
                    args.get(i + 1).map_or("", String::as_str)
                } else {
                    val
                };
                if is_uuid(val) {
                    return Some(val.to_owned());
                }
            }
        }
        None
    }

    /// `--resume latest`, `-r 1` or `--session-file` name no session id.
    fn resumes_unnamed(&self, args: &[String]) -> bool {
        let resumes = args.iter().any(|a| {
            let name = a.split_once('=').map_or(a.as_str(), |(n, _)| n);
            matches!(name, "-r" | "--resume" | "--session-file")
        });
        resumes && self.recorded_id(args).is_none()
    }

    fn find(&self, pod: &PodView) -> Result<Option<Info>, FindError> {
        let Some(home) = self.0.home_of(pod) else {
            return Ok(None);
        };
        let mut all = Vec::new();
        for proj in list(&home.join("tmp"), |_| true) {
            if !same_root(&proj, &pod.cwd) {
                continue;
            }
            for path in chat_files(&proj) {
                let Some(head) = read_head(&path).filter(|h| {
                    !h.session_id.is_empty() && (h.kind.is_empty() || h.kind == "main")
                }) else {
                    continue;
                };
                let Ok(active) = fs::metadata(&path).and_then(|m| m.modified()) else {
                    continue;
                };
                let start = OffsetDateTime::parse(&head.start_time, &Rfc3339)
                    .ok()
                    .map(SystemTime::from);
                all.push(Session {
                    sid: head.session_id,
                    start,
                    active,
                });
            }
        }
        let recorded = pod.recorded_id();
        let floor = born_after(pod.started);
        let fresh = all
            .iter()
            .filter(|s| s.start.is_some_and(|t| t >= floor))
            .cloned()
            .collect();
        let rec = (!recorded.is_empty())
            .then(|| all.iter().find(|s| s.sid == recorded).cloned())
            .flatten();
        Ok(
            pick(fresh, rec, pod, |s| &s.sid, |s| s.start, "gemini")?.map(|s| Info {
                sid: s.sid,
                active: Some(s.active),
                ..Info::default()
            }),
        )
    }

    fn resume_argv(&self, name: &str, args: &[String], info: &Info) -> Vec<String> {
        let mut out = vec![name.to_owned()];
        out.extend(self.0.clean(args, &HashSet::new(), Positionals::Drop));
        if !info.empty {
            out.extend(["--resume".to_owned(), info.sid.clone()]);
        }
        out
    }

    /// Gemini deletes a chat it judges not resumable as it exits (seen live: a cancelled
    /// prompt with no reply). Gone only when this folder's project is there and its chats
    /// folder reads in full (one pass), with every chat file naming a session other than
    /// `sid`. Anything cryopod cannot read means it cannot tell.
    fn session_gone(&self, home: Option<&Path>, cwd: &str, sid: &str) -> bool {
        let Some(home) = home.map(Path::to_path_buf).or_else(|| self.home()) else {
            return false;
        };
        let mut project = false;
        for proj in list(&home.join("tmp"), |_| true) {
            if !same_root(&proj, cwd) {
                continue;
            }
            project = true;
            let entries = match fs::read_dir(proj.join("chats")) {
                Ok(e) => e,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => return false,
            };
            for entry in entries {
                let Some(name) = entry
                    .as_ref()
                    .ok()
                    .and_then(|e| e.file_name().into_string().ok())
                else {
                    return false;
                };
                if !is_chat_name(&name) {
                    continue;
                }
                match read_head(&proj.join("chats").join(&name)) {
                    Some(h) if !h.session_id.is_empty() && h.session_id != sid => {}
                    _ => return false, // this chat, or one cryopod cannot rule out
                }
            }
        }
        project
    }
}
