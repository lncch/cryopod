//! Kimi Code: sessions in `<home>/sessions/wd_<slug>_<hash>/session_<uuid>/state.json`. A turn
//! holds `<home>/locks/sessions/<id>.lock` (with the holder's pid) until 3 s after it ends, so
//! a lock held by the pod's process names its session exactly and says it is busy; otherwise
//! the session born in this folder after the pod started is taken, as for codex.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::{
    born_after, flag_value, from_unix_ms_f64, has_flag, list, null_as_default, only, pick, Agent,
    Base, FindError, Info, PodView,
};
use crate::help::Positionals;

pub(super) struct Kimi(pub(super) Base);

impl Kimi {
    pub(super) fn new(bin: &Path, state_dir: &Path) -> Kimi {
        let mut b = Base::new("kimi", bin, state_dir);
        // --agent, --agent-file and --environment are bound at session creation: Kimi refuses
        // them together with --session.
        b.drop = HashSet::from([
            "-S",
            "--session",
            "-r",
            "--resume",
            "-c",
            "--continue",
            "-C",
            "-p",
            "--prompt",
            "--agent",
            "--agent-file",
            "--environment",
            "--environment-cwd",
        ]);
        b.oneshot.extend(["-p", "--prompt"]);
        b.home_env = Some("KIMI_CODE_HOME");
        b.home_dir = Some(".kimi-code");
        Kimi(b)
    }
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
struct State {
    #[serde(deserialize_with = "null_as_default")]
    id: String,
    #[serde(deserialize_with = "null_as_default")]
    cwd: String,
    #[serde(deserialize_with = "null_as_default")]
    title: String,
    #[serde(rename = "createdAt")]
    #[serde(deserialize_with = "null_as_default")]
    created_at: f64,
    #[serde(rename = "updatedAt")]
    #[serde(deserialize_with = "null_as_default")]
    updated_at: f64,
    #[serde(deserialize_with = "null_as_default")]
    archived: bool,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Holder {
    #[serde(deserialize_with = "null_as_default")]
    pid: i64,
    /// Milliseconds.
    #[serde(rename = "startedAt")]
    #[serde(deserialize_with = "null_as_default")]
    started_at: f64,
}

/// Kimi's folder slug for a working directory: its base name in lower case, each run of other
/// characters than `[a-z0-9._-]` as one `-`, trimmed of `-`, at most 40 characters.
fn slug(cwd: &str) -> String {
    let base = cwd
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default();
    let mut s = String::new();
    let mut run = false;
    for c in base.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-') {
            s.push(c);
            run = false;
        } else if !run {
            s.push('-');
            run = true;
        }
    }
    let s: String = s.trim_matches('-').chars().take(40).collect();
    let s = s.trim_matches('-');
    if matches!(s, "" | "." | "..") {
        "workspace".to_owned()
    } else {
        s.to_owned()
    }
}

fn read_state(path: &Path) -> Option<State> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

/// The session folders Kimi keeps for `cwd`: `wd_<slug>_<12 hex digits>`.
fn workdirs(sessions: &Path, cwd: &str) -> Vec<PathBuf> {
    let prefix = format!("wd_{}_", slug(cwd));
    list(sessions, |n| {
        n.strip_prefix(&prefix)
            .is_some_and(|h| h.len() == 12 && h.bytes().all(|b| b.is_ascii_hexdigit()))
    })
}

impl Agent for Kimi {
    fn base(&self) -> &Base {
        &self.0
    }

    fn recorded_id(&self, args: &[String]) -> Option<String> {
        flag_value(args, &["-S", "--session", "-r", "--resume"])
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    }

    /// `-S` with no id opens a picker; `-c`/`-C` take the last session of the folder.
    fn resumes_unnamed(&self, args: &[String]) -> bool {
        let picker = has_flag(args, &["-S", "--session", "-r", "--resume"])
            && self.recorded_id(args).is_none();
        picker || has_flag(args, &["-c", "--continue", "-C"])
    }

    fn find(&self, pod: &PodView) -> Result<Option<Info>, FindError> {
        let Some(home) = self.0.home_of(pod) else {
            return Ok(None);
        };
        let sessions = home.join("sessions");
        let lock_dir = home.join("locks").join("sessions");
        // A missing lock folder holds no lock; one that cannot be read leaves busy unknown.
        let locks_known =
            fs::read_dir(&lock_dir).map_or_else(|e| e.kind() == io::ErrorKind::NotFound, |_| true);
        let floor = born_after(pod.started);
        let mut locked = HashSet::new();
        let mut mine = Vec::new();
        for path in list(&lock_dir, |n| n.ends_with(".lock")) {
            let Some(sid) = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_suffix(".lock"))
                .map(str::to_owned)
            else {
                continue;
            };
            let holder = fs::read(&path)
                .ok()
                .and_then(|d| serde_json::from_slice::<Holder>(&d).ok());
            let ours = holder.is_some_and(|h| {
                pod.pids().any(|p| i64::from(p) == h.pid)
                    && from_unix_ms_f64(h.started_at).is_some_and(|t| t >= floor)
            });
            if ours {
                mine.push(sid.clone());
            }
            locked.insert(sid);
        }
        if let Some(sid) = only(mine, "kimi")? {
            let state = list(&sessions, |_| true)
                .into_iter()
                .find_map(|wd| read_state(&wd.join(&sid).join("state.json")))
                .unwrap_or_default();
            return Ok(Some(Info {
                title: state.title,
                active: from_unix_ms_f64(state.updated_at),
                busy_known: true,
                busy: true,
                sid,
                ..Info::default()
            }));
        }
        let all: Vec<State> = workdirs(&sessions, &pod.cwd)
            .into_iter()
            .flat_map(|wd| list(&wd, |n| n.starts_with("session_")))
            .filter_map(|dir| read_state(&dir.join("state.json")))
            .filter(|s| s.cwd == pod.cwd && !s.archived && !s.id.is_empty())
            .collect();
        let recorded = pod.recorded_id();
        let fresh = all
            .iter()
            .filter(|s| from_unix_ms_f64(s.created_at).is_some_and(|t| t >= floor))
            .cloned()
            .collect();
        let rec = all
            .iter()
            .find(|s| !recorded.is_empty() && s.id == recorded)
            .cloned();
        let born = |s: &State| from_unix_ms_f64(s.created_at);
        Ok(pick(fresh, rec, pod, |s| &s.id, born, "kimi")?.map(|s| {
            // no lock held by the pod's process: idle, unless another process holds one
            let busy_known = locks_known && !locked.contains(&s.id);
            Info {
                active: from_unix_ms_f64(s.updated_at),
                busy_known,
                sid: s.id,
                title: s.title,
                ..Info::default()
            }
        }))
    }

    fn resume_argv(&self, name: &str, args: &[String], info: &Info) -> Vec<String> {
        let mut out = vec![name.to_owned()];
        out.extend(self.0.clean(args, &HashSet::new(), Positionals::Drop));
        out.extend(["-S".to_owned(), info.sid.clone()]);
        out
    }
}
