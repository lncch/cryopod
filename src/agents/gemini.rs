//! Gemini: chat files under `<home>/tmp/<project>/chats`, the project folder in `.project_root`.

use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::time::SystemTime;

use serde::de::DeserializeOwned;
use serde::Deserialize;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use super::{born_after, list, null_as_default, pick, Agent, Base, FindError, Info, PodView};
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

/// `8-4-4-4-12` hex digits.
fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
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
            let same =
                fs::read_to_string(proj.join(".project_root")).is_ok_and(|t| t.trim() == pod.cwd);
            if !same {
                continue;
            }
            // Go's glob `session-*.json*`.
            let chats = list(&proj.join("chats"), |n| {
                n.strip_prefix("session-")
                    .is_some_and(|r| r.contains(".json"))
            });
            for path in chats {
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
        out.extend(["--resume".to_owned(), info.sid.clone()]);
        out
    }
}
