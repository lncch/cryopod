//! Qwen Code (a gemini-cli fork): `<home>/sessions/<pid>.json` maps each running session's pid
//! to its id and is patched on `/clear` and `/resume`; older builds only write the sidecar
//! `<runtime>/projects/<cwd>/chats/<id>.runtime.json`. The transcript is `<id>.jsonl` beside it.

use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::{
    born_after, from_unix_ms_f64, from_unix_secs_f64, list, null_as_default, only, uuid_resume,
    Agent, Base, FindError, Info, PodView,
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

    /// A bare `qwen "question"` answers and exits; `-i` (a value flag) keeps it interactive.
    fn interactive(&self, args: &[String]) -> bool {
        self.0.interactive(args) && help::positionals(args, &self.0.help(&[]).flags).is_empty()
    }

    /// `--session-id` names a new session; `--resume` names one only by UUID (other values
    /// match titles); `--fork-session` makes a new session.
    fn recorded_id(&self, args: &[String]) -> Option<String> {
        uuid_resume(args, &["--session-id"], &["-r", "--resume"]).0
    }

    fn resumes_unnamed(&self, args: &[String]) -> bool {
        uuid_resume(args, &["--session-id"], &["-r", "--resume"]).1
    }

    fn find(&self, pod: &PodView) -> Result<Option<Info>, FindError> {
        let Some(home) = self.0.home_of(pod) else {
            return Ok(None);
        };
        // The agent inherits the pod's environment, so QWEN_RUNTIME_DIR here is the agent's;
        // the pod's home is QWEN_HOME (sessions/<pid>.json lives there either way).
        let runtime = env::var_os("QWEN_RUNTIME_DIR")
            .filter(|v| !v.is_empty())
            .map_or_else(|| home.clone(), PathBuf::from);
        let floor = born_after(pod.started);
        let records: Vec<String> = pod
            .pids()
            .filter_map(|pid| {
                let data = fs::read(home.join("sessions").join(format!("{pid}.json"))).ok()?;
                let r: Record = serde_json::from_slice(&data).ok()?;
                let fresh = from_unix_ms_f64(r.started_at).is_some_and(|t| t >= floor);
                (r.pid == i64::from(pid) && fresh).then_some(r.session_id)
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
                .map(|s| s.session_id)
                .collect()
        } else {
            records
        };
        let Some(sid) = only(found, "qwen")?.filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        // The transcript may sit under any project folder (a /cd, another spelling of the cwd).
        // None means cryopod cannot tell an empty chat from a missing one: refuse, never "empty".
        let transcript = format!("{sid}.jsonl");
        let Some(active) = list(&runtime.join("projects"), |_| true)
            .into_iter()
            .filter_map(|dir| {
                fs::metadata(dir.join("chats").join(&transcript))
                    .ok()?
                    .modified()
                    .ok()
            })
            .max()
        else {
            return Ok(None);
        };
        Ok(Some(Info {
            sid,
            active: Some(active),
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
