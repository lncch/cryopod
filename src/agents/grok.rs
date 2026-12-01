//! Grok Build: `<home>/active_sessions.json` maps each open TUI's pid to its session; the title
//! is in `<home>/sessions/<cwd>/<id>/summary.json`. The community `grok-cli` uses the same name
//! and home but writes no registry, so without an entry for this pod there is no session.

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::time::SystemTime;

use serde::Deserialize;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use super::{
    born_after, list, null_as_default, only, uuid_resume, Agent, Base, FindError, Info, PodView,
};
use crate::help::Positionals;

pub(super) struct Grok(pub(super) Base);

impl Grok {
    pub(super) fn new(bin: &Path, state_dir: &Path) -> Grok {
        let mut b = Base::new("grok", bin, state_dir);
        b.drop = HashSet::from([
            "-r",
            "--resume",
            "-c",
            "--continue",
            "--load",
            "-s",
            "--session-id",
            "--fork-session",
        ]);
        let oneshot = [
            "-p",
            "--single",
            "--print",
            "--prompt-json",
            "--prompt-file",
        ];
        b.drop.extend(oneshot);
        b.oneshot.extend(oneshot);
        b.home_env = Some("GROK_HOME");
        b.home_dir = Some(".grok");
        Grok(b)
    }
}

/// One entry of `active_sessions.json`.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Active {
    #[serde(deserialize_with = "null_as_default")]
    session_id: String,
    #[serde(deserialize_with = "null_as_default")]
    pid: i64,
    #[serde(deserialize_with = "null_as_default")]
    opened_at: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Summary {
    #[serde(rename = "session_summary")]
    #[serde(deserialize_with = "null_as_default")]
    title: String,
    #[serde(deserialize_with = "null_as_default")]
    updated_at: String,
    /// `None` when absent: only a written 0 says the session has no messages.
    num_messages: Option<u64>,
}

fn rfc3339(s: &str) -> Option<SystemTime> {
    OffsetDateTime::parse(s, &Rfc3339)
        .ok()
        .map(SystemTime::from)
}

impl Agent for Grok {
    fn base(&self) -> &Base {
        &self.0
    }

    /// `--session-id` names a new session; `--resume`/`--load` name one only by UUID (any other
    /// value matches titles); `--fork-session` makes a new session.
    fn recorded_id(&self, args: &[String]) -> Option<String> {
        uuid_resume(args, &["-s", "--session-id"], &["-r", "--resume", "--load"]).0
    }

    fn resumes_unnamed(&self, args: &[String]) -> bool {
        uuid_resume(args, &["-s", "--session-id"], &["-r", "--resume", "--load"]).1
    }

    fn find(&self, pod: &PodView) -> Result<Option<Info>, FindError> {
        let Some(home) = self.0.home_of(pod) else {
            return Ok(None);
        };
        let Ok(data) = fs::read(home.join("active_sessions.json")) else {
            return Ok(None);
        };
        // grok itself treats a corrupt registry as empty
        let entries: Vec<Active> = serde_json::from_slice(&data).unwrap_or_default();
        let floor = born_after(pod.started);
        let mine = entries.into_iter().filter(|e| {
            pod.pids().any(|p| i64::from(p) == e.pid)
                && rfc3339(&e.opened_at).is_some_and(|t| t >= floor)
        });
        let Some(sid) = only(mine.map(|e| e.session_id), "grok")?.filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        // No readable summary (not written yet, or mid-write): cryopod cannot tell an empty
        // session from a full one, so it refuses rather than thaw into a new session.
        let Some(summary) = list(&home.join("sessions"), |_| true)
            .into_iter()
            .find_map(|dir| fs::read(dir.join(&sid).join("summary.json")).ok())
            .and_then(|d| serde_json::from_slice::<Summary>(&d).ok())
        else {
            return Ok(None);
        };
        Ok(Some(Info {
            active: rfc3339(&summary.updated_at),
            empty: summary.num_messages == Some(0),
            title: summary.title,
            sid,
            ..Info::default()
        }))
    }

    fn resume_argv(&self, name: &str, args: &[String], info: &Info) -> Vec<String> {
        let mut out = vec![name.to_owned()];
        // the positional is the first prompt: never send it twice
        out.extend(self.0.clean(args, &HashSet::new(), Positionals::Drop));
        if !info.empty {
            out.extend(["--resume".to_owned(), info.sid.clone()]);
        }
        out
    }
}
