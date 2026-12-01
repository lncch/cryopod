//! Qwen Code (a gemini-cli fork): `<home>/sessions/<pid>.json` maps each running session's pid
//! to its id and is patched on `/clear` and `/resume`; older builds only write the sidecar
//! `<runtime>/projects/<cwd>/chats/<id>.runtime.json`. The transcript is `<id>.jsonl` beside it.

use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::{
    born_after, flag_value, from_unix_ms_f64, from_unix_secs_f64, has_flag, is_uuid, list,
    null_as_default, only, Agent, Base, FindError, Info, PodView,
};
use crate::help::{self, Positionals};

pub(super) struct Qwen(pub(super) Base);

impl Qwen {
    pub(super) fn new(bin: &Path, state_dir: &Path) -> Qwen {
        let mut b = Base::new("qwen", bin, state_dir);
        b.drop = HashSet::from([
            "-r",
            "--resume",
            "-c",
            "--continue",
            "--session-id",
            "--fork-session",
            "-p",
            "--prompt",
            "-i",
            "--prompt-interactive",
        ]);
        b.oneshot.extend(["-p", "--prompt"]);
        b.home_env = Some("QWEN_HOME");
        b.home_dir = Some(".qwen");
        Qwen(b)
    }
}

/// `<home>/sessions/<pid>.json`.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Record {
    #[serde(deserialize_with = "null_as_default")]
    pid: i64,
    #[serde(rename = "sessionId")]
    #[serde(deserialize_with = "null_as_default")]
    session_id: String,
    #[serde(deserialize_with = "null_as_default")]
    cwd: String,
    /// Milliseconds.
    #[serde(rename = "startedAt")]
    #[serde(deserialize_with = "null_as_default")]
    started_at: f64,
}

/// `<id>.runtime.json`.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Sidecar {
    #[serde(deserialize_with = "null_as_default")]
    pid: i64,
    #[serde(deserialize_with = "null_as_default")]
    session_id: String,
    #[serde(deserialize_with = "null_as_default")]
    work_dir: String,
    /// Seconds.
    #[serde(deserialize_with = "null_as_default")]
    started_at: f64,
}

/// Qwen's project folder name: every character that is not ASCII alphanumeric becomes `-`.
fn project(cwd: &str) -> String {
    cwd.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

impl Agent for Qwen {
    fn base(&self) -> &Base {
        &self.0
    }

    /// A bare `qwen "question"` answers and exits; `-i` keeps it interactive.
    fn interactive(&self, args: &[String]) -> bool {
        self.0.interactive(args)
            && (has_flag(args, &["-i", "--prompt-interactive"])
                || help::positionals(args, &self.0.help(&[]).flags).is_empty())
    }

    /// `--session-id` names a new session; `--resume` names one only by UUID (other values
    /// match titles); `--fork-session` makes a new random id.
    fn recorded_id(&self, args: &[String]) -> Option<String> {
        if let Some(id) = flag_value(args, &["--session-id"]).filter(|v| !v.is_empty()) {
            return Some(id.to_owned());
        }
        if has_flag(args, &["--fork-session"]) {
            return None;
        }
        flag_value(args, &["-r", "--resume"])
            .filter(|v| is_uuid(v))
            .map(str::to_owned)
    }

    fn resumes_unnamed(&self, args: &[String]) -> bool {
        let resumes = has_flag(args, &["-r", "--resume", "-c", "--continue"]);
        resumes && self.recorded_id(args).is_none()
    }

    fn find(&self, pod: &PodView) -> Result<Option<Info>, FindError> {
        let Some(home) = self.0.home_of(pod) else {
            return Ok(None);
        };
        let runtime = pod
            .home
            .clone()
            .or_else(|| {
                env::var_os("QWEN_RUNTIME_DIR")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
            })
            .unwrap_or_else(|| home.clone());
        let floor = born_after(pod.started);
        let records: Vec<(String, String)> = pod
            .pids()
            .filter_map(|pid| {
                let data = fs::read(home.join("sessions").join(format!("{pid}.json"))).ok()?;
                let r: Record = serde_json::from_slice(&data).ok()?;
                let fresh = from_unix_ms_f64(r.started_at).is_some_and(|t| t >= floor);
                (r.pid == i64::from(pid) && fresh).then_some((r.session_id, r.cwd))
            })
            .collect();
        let found = if records.is_empty() {
            // older builds: the sidecar in this folder's project
            let chats = runtime
                .join("projects")
                .join(project(&pod.cwd))
                .join("chats");
            list(&chats, |n| n.ends_with(".runtime.json"))
                .into_iter()
                .filter_map(|p| serde_json::from_slice::<Sidecar>(&fs::read(p).ok()?).ok())
                .filter(|s| {
                    pod.pids().any(|p| i64::from(p) == s.pid)
                        && from_unix_secs_f64(s.started_at).is_some_and(|t| t >= floor)
                })
                .map(|s| (s.session_id, s.work_dir))
                .collect()
        } else {
            records
        };
        let cwd = found.first().map(|(_, c)| c.clone()).unwrap_or_default();
        let Some(sid) = only(found.into_iter().map(|(s, _)| s), "qwen")?.filter(|s| !s.is_empty())
        else {
            return Ok(None);
        };
        let cwd = if cwd.is_empty() { pod.cwd.clone() } else { cwd };
        let transcript = runtime
            .join("projects")
            .join(project(&cwd))
            .join("chats")
            .join(format!("{sid}.jsonl"));
        let active = fs::metadata(transcript).and_then(|m| m.modified()).ok();
        Ok(Some(Info {
            sid,
            active,
            // no transcript yet: nothing to resume
            empty: active.is_none(),
            ..Info::default()
        }))
    }

    fn resume_argv(&self, name: &str, args: &[String], info: &Info) -> Vec<String> {
        let mut out = vec![name.to_owned()];
        // the positional is a prompt: never send it twice
        out.extend(self.0.clean(args, &HashSet::new(), Positionals::Drop));
        if !info.empty {
            out.extend(["--resume".to_owned(), info.sid.clone()]);
        }
        out
    }
}
