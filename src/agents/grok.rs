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
    born_after, flag_value, has_flag, is_uuid, list, null_as_default, only, Agent, Base, FindError,
    Info, PodView,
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
    #[serde(deserialize_with = "null_as_default")]
    session_summary: String,
    #[serde(deserialize_with = "null_as_default")]
    updated_at: String,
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
    /// value matches titles). `--fork-session` without `--session-id` makes a new random id.
    fn recorded_id(&self, args: &[String]) -> Option<String> {
        if let Some(id) = flag_value(args, &["-s", "--session-id"]).filter(|v| !v.is_empty()) {
            return Some(id.to_owned());
        }
        if has_flag(args, &["--fork-session"]) {
            return None;
        }
        flag_value(args, &["-r", "--resume", "--load"])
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
        let summary = list(&home.join("sessions"), |_| true)
            .into_iter()
            .find_map(|dir| fs::read(dir.join(&sid).join("summary.json")).ok())
            .and_then(|d| serde_json::from_slice::<Summary>(&d).ok());
        Ok(Some(Info {
            title: summary
                .as_ref()
                .map(|s| s.session_summary.clone())
                .unwrap_or_default(),
            active: summary.as_ref().and_then(|s| rfc3339(&s.updated_at)),
            empty: summary.is_none(),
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
