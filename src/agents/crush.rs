//! Crush (Charm): sessions in the project's `.crush/crush.db` (table `sessions`, read-only),
//! the nearest `.crush` up from the working folder. A row has no folder and nothing maps a
//! crush process to its session (the data-dir lock is taken only by crush's server), so the
//! one top-level session born in the project after the pod started is taken through `pick`,
//! with every crush pod in the project as a rival. Crush writes the row on the first prompt.

use std::collections::HashSet;
use std::env;
use std::path::Path;
use std::time::Duration;

use super::{
    after_first_key, born_after, elsewhere_flags, has_flag, is_uuid, named, open_ro, pick, rows,
    scope, Agent, Base, FindError, Info, Named, PodView, Row,
};
use crate::help::{self, Positionals};

/// The value flags of bare `crush`, from `internal/cmd/root.go` and `prompt_flag.go`. Crush's
/// help (fang) prints no value names, so it is not run.
const FLAGS: &str = "Options:
  -c, --cwd <DIR>
  -D, --data-dir <DIR>
  -H, --host <HOST>
  --channels <LIST>
  --prompt <NAME=PATH>
  -s, --session <ID>
";

const SESSION: [&str; 2] = ["-s", "--session"];
const CONTINUE: [&str; 2] = ["-C", "--continue"];

pub(super) struct Crush(pub(super) Base);

impl Crush {
    pub(super) fn new(bin: &Path, state_dir: &Path) -> Crush {
        let mut b = Base::new("crush", bin, state_dir);
        b.drop = HashSet::from(["-s", "--session", "-C", "--continue"]);
        b.oneshot = HashSet::from(["-h", "--help", "-v", "--version"]);
        b.load = Box::new(|_| help::parse(FLAGS, "crush"));
        Crush(b)
    }
}

impl Agent for Crush {
    fn base(&self) -> &Base {
        &self.0
    }

    /// Only bare `crush` starts the TUI: a first word is a subcommand (`run`, `session`, ...)
    /// or an error (crush takes no prompt).
    fn interactive(&self, args: &[String]) -> bool {
        self.0.interactive(args) && help::positionals(args, &self.0.help(&[]).flags).is_empty()
    }

    /// `-s` names a session exactly only by its UUID; other values are hash prefixes.
    fn recorded_id(&self, args: &[String]) -> Option<String> {
        match named(args, &SESSION) {
            Named::Id(v) if is_uuid(v) && !has_flag(args, &CONTINUE) => Some(v.to_owned()),
            _ => None,
        }
    }

    fn resumes_unnamed(&self, args: &[String]) -> bool {
        has_flag(args, &CONTINUE)
            || match named(args, &SESSION) {
                Named::Absent => false,
                Named::Unnamed => true,
                Named::Id(v) => !is_uuid(v),
            }
    }

    fn find(&self, pod: &PodView) -> Result<Option<Info>, FindError> {
        // another data dir or folder: a store cryopod does not look in
        // (`--clean` uses a temporary one, which crush deletes on exit)
        let moved = has_flag(&pod.args, &["--clean"])
            || env::var_os("CRUSH_DATA_DIR").is_some_and(|v| !v.is_empty());
        if moved || has_flag(&pod.args, elsewhere_flags("crush")) {
            return Ok(None);
        }
        let db = scope("crush", &pod.cwd).join(".crush").join("crush.db");
        if !db.is_file() {
            return Ok(None);
        }
        let con = open_ro(&db)?;
        // a row with a parent is a sub-agent's or a title's session
        let top: Vec<Row> = rows(&con, "SELECT * FROM sessions", [])?
            .into_iter()
            .filter(|r| r.str("parent_session_id").is_empty())
            .collect();
        let recorded = pod.recorded_id();
        // An older session used since the pod started: the TUI may have switched to it, or
        // another crush runs it; either way the pod's open session is unknown.
        // The same instant as the "born since the start" bound. A whole-second `updated_at`
        // may be up to a second behind the real write, so it counts if that second reaches it.
        let floor = born_after(pod.started);
        let used = |r: &Row| {
            r.secs("updated_at")
                .is_some_and(|u| u + Duration::from_secs(1) > floor)
        };
        if let Some(old) = top.iter().find(|r| {
            r.secs("created_at").is_none_or(|b| b < floor) && used(r) && r.str("id") != recorded
        }) {
            return Err(FindError::Ambiguous(format!(
                "crush session {} in this project was used since this pod started (a session switch, or another crush); cryopod cannot tell which session this pod has open",
                old.str("id")
            )));
        }
        let rec = top
            .iter()
            .find(|r| !recorded.is_empty() && r.str("id") == recorded)
            .cloned();
        let born = |r: &Row| r.secs("created_at");
        // crush writes a row on the first prompt: one from before the pod's first key is another run's
        let fresh = after_first_key(
            &top,
            pod,
            pod.prompt_floor(),
            |r| r.str("id"),
            born,
            |r| r.secs("updated_at"),
            "crush",
        )?;
        let Some(s) = pick(fresh, rec, pod, |r| r.str("id"), born, "crush")? else {
            return Ok(None);
        };
        Ok(Some(Info {
            sid: s.str("id").to_owned(),
            title: s.str("title").to_owned(),
            active: s.secs("updated_at"),
            empty: s.num("message_count") == 0,
            ..Info::default()
        }))
    }

    fn resume_argv(&self, name: &str, args: &[String], info: &Info) -> Vec<String> {
        let mut out = vec![name.to_owned()];
        out.extend(self.0.clean(args, &HashSet::new(), Positionals::Drop));
        if !info.empty {
            out.extend(["-s".to_owned(), info.sid.clone()]);
        }
        out
    }
}
