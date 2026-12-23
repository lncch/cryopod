//! Claude Code: a pid file per process under `<home>/sessions`, transcripts under
//! `<home>/projects/*/<sid>.jsonl`.

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::time::SystemTime;

use serde::Deserialize;

use super::{from_unix_ms_f64, list, null_as_default, Agent, Base, FindError, Info, PodView};
use crate::help::Positionals;

pub(super) struct Claude(pub(super) Base);

impl Claude {
    pub(super) fn new(bin: &Path, state_dir: &Path) -> Claude {
        let mut b = Base::new("claude", bin, state_dir);
        b.drop = HashSet::from([
            "-r",
            "--resume",
            "-c",
            "--continue",
            "--session-id",
            "--fork-session",
            "--from-pr",
        ]);
        b.oneshot.extend(["-p", "--print"]);
        b.home_env = Some("CLAUDE_CONFIG_DIR");
        b.home_dir = Some(".claude");
        Claude(b)
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct PidFile {
    #[serde(deserialize_with = "null_as_default")]
    pid: i32,
    #[serde(rename = "sessionId")]
    #[serde(deserialize_with = "null_as_default")]
    session_id: String,
    #[serde(deserialize_with = "null_as_default")]
    name: String,
    #[serde(deserialize_with = "null_as_default")]
    status: String,
    #[serde(rename = "updatedAt")]
    #[serde(deserialize_with = "null_as_default")]
    updated_at: f64,
    /// When the last prompt was sent; absent before the first one.
    #[serde(rename = "promptedAt")]
    #[serde(deserialize_with = "null_as_default")]
    prompted_at: f64,
    /// Set while Remote Control is on.
    #[serde(rename = "bridgeSessionId")]
    #[serde(deserialize_with = "null_as_default")]
    bridge: String,
}

impl Agent for Claude {
    fn base(&self) -> &Base {
        &self.0
    }

    fn find(&self, pod: &PodView) -> Result<Option<Info>, FindError> {
        let Some(home) = self.0.home_of(pod) else {
            return Ok(None);
        };
        // A fresh struct per file, so one file's fields never leak into the next.
        let found = std::iter::once(&pod.child)
            .chain(&pod.child_tree)
            .find_map(|&pid| {
                let data = fs::read(home.join("sessions").join(format!("{pid}.json"))).ok()?;
                serde_json::from_slice::<PidFile>(&data)
                    .ok()
                    .filter(|f| f.pid == pid)
            });
        let Some(d) = found.filter(|d| !d.session_id.is_empty()) else {
            return Ok(None);
        };
        let transcript = format!("{}.jsonl", d.session_id);
        let logs: Vec<SystemTime> = list(&home.join("projects"), |_| true)
            .into_iter()
            .filter_map(|dir| fs::metadata(dir.join(&transcript)).ok()?.modified().ok())
            .collect();
        let mut active = logs.iter().max().copied();
        if logs.is_empty() && d.updated_at > 0.0 {
            active = from_unix_ms_f64(d.updated_at);
        }
        let mut info = Info {
            sid: d.session_id,
            title: d.name,
            // No status field: busy state unknown, so the quiet-output rule decides.
            busy_known: !d.status.is_empty(),
            busy: !d.status.is_empty() && d.status != "idle",
            active,
            empty: logs.is_empty(),
            ..Info::default()
        };
        // CLAUDE_CODE_SKIP_PROMPT_HISTORY: a chat with nothing on disk to resume
        if logs.is_empty() && d.prompted_at > 0.0 {
            info.pinned = true;
            "Claude has not saved this chat to disk, so a freeze would lose it"
                .clone_into(&mut info.pinned_why);
        }
        if !d.bridge.is_empty() {
            info.pinned = true;
            "Remote Control is on (a phone or browser may be attached); run /remote-control and disconnect first".clone_into(&mut info.pinned_why);
        }
        Ok(Some(info))
    }

    fn resume_argv(&self, name: &str, args: &[String], info: &Info) -> Vec<String> {
        let mut out = vec![name.to_owned()];
        out.extend(self.0.clean(args, &HashSet::new(), Positionals::Drop));
        if !info.empty {
            out.extend(["--resume".to_owned(), info.sid.clone()]);
        }
        out
    }
}
