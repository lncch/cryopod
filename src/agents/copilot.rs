//! GitHub Copilot CLI: sessions are `<home>/session-state/<id>/` (`<home>` = `COPILOT_HOME`
//! or `~/.copilot`). Nothing on disk tells which session a fresh `copilot` opened, so the pod
//! names it: on its first start cryopod adds `--session-id <new uuid>` (copilot creates a
//! session with that id), and the pod's args then record the id exactly. A thaw resumes with
//! `--session-id` too, as copilot's own `/restart` does. Each session copilot holds open has an
//! `inuse.<pid>.lock` in its folder (the name is read from the package's strings; its contents
//! are not used): the pod's process must hold one on the recorded session, and a lock of it on
//! another session (`/new`, `/resume`, `/fork`) refuses.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use super::{
    clean_path, has_flag, is_uuid, list, named, new_uuid, Agent, Base, FindError, Info, Named,
    PodView,
};
use crate::help::{self, Positionals};

/// The value options seen in the 1.0.118 package (`cli-main.js`, `cli-native.node`), as a
/// help text. Copilot takes no bare words, so a value flag missing here shows up as a word and
/// the run is not taken as interactive (passed through, never frozen). For the same reason the
/// optional values (`-r [value]`, `-w [name]`, `--connect [id]`) are read as values: a word
/// after them can only be theirs.
const FLAGS: &str = "Options:
  -p, --prompt <text>
  -i, --interactive <prompt>
  -r, --resume <value>
  --session-id <id>
  --new-session-id <uuid>
  -n, --name <name>
  -C <dir>
  -w, --worktree <name>
  --connect <id>
  --add-dir <dir>
  --model <model>
  --agent <agent>
  --reasoning-effort <level>
  --effort <level>
  --context <c>
  --auto-tier <t>
  --fusion-tier <t>
  --mode <mode>
  --config-dir <dir>
  --log-dir <dir>
  --log-level <level>
  --allow-tool <tool>
  --deny-tool <tool>
  --available-tools <tools>
  --excluded-tools <tools>
  --additional-mcp-config <json>
";

const RESUME: [&str; 2] = ["-r", "--resume"];
const ID: [&str; 1] = ["--session-id"];
const NEW_ID: [&str; 1] = ["--new-session-id"];
/// Every flag that picks or names the session.
const ANY: [&str; 5] = [
    "-r",
    "--resume",
    "--continue",
    "--session-id",
    "--new-session-id",
];
/// A cloud, remote or AHP session: copilot reads no `--session-id` for it (`cli-main.js` returns
/// before it), and it is not in the local store.
const REMOTE: [&str; 3] = ["--cloud", "--connect", "--ahp"];

pub(super) struct Copilot(pub(super) Base);

impl Copilot {
    pub(super) fn new(bin: &Path, state_dir: &Path) -> Copilot {
        let mut b = Base::new("copilot", bin, state_dir);
        b.drop = HashSet::from([
            "-r",
            "--resume",
            "--continue",
            "--session-id",
            "--new-session-id",
            // copilot exits when --name meets --session-id of a session that exists
            "-n",
            "--name",
            "-p",
            "--prompt",
            "-i",
            "--interactive",
            "--cloud",
            "--connect",
            "--ahp",
        ]);
        b.oneshot = HashSet::from([
            "-h",
            "--help",
            "-v",
            "--version",
            "-p",
            "--prompt",
            "--acp",
            "--server",
            "--headless",
            "--stdio",
        ]);
        b.home_env = Some("COPILOT_HOME");
        b.home_dir = Some(".copilot");
        b.load = Box::new(|_| help::parse(FLAGS, "copilot"));
        Copilot(b)
    }
}

impl Agent for Copilot {
    fn base(&self) -> &Base {
        &self.0
    }

    /// Copilot takes no bare words: a first word is a subcommand or an unquoted-prompt error.
    fn interactive(&self, args: &[String]) -> bool {
        self.0.interactive(args) && help::positionals(args, &self.0.help(&[]).flags).is_empty()
    }

    /// `--session-id` and `--new-session-id` name a session by UUID, as does `--resume` with a
    /// full id (other values are prefixes or names). `--continue` wins over `--session-id`,
    /// and with `--resume` copilot ignores it, so a mix names nothing.
    fn recorded_id(&self, args: &[String]) -> Option<String> {
        if has_flag(args, &["--continue"]) {
            return None;
        }
        let ((Named::Id(id), Named::Absent, Named::Absent)
        | (Named::Absent, Named::Id(id), Named::Absent)
        | (Named::Absent, Named::Absent, Named::Id(id))) =
            (named(args, &RESUME), named(args, &ID), named(args, &NEW_ID))
        else {
            return None;
        };
        is_uuid(id).then(|| id.to_owned())
    }

    fn resumes_unnamed(&self, args: &[String]) -> bool {
        has_flag(args, &ANY) && self.recorded_id(args).is_none()
    }

    /// A new interactive session named by no flag gets `--session-id <new uuid>`.
    fn preset_session(&self, args: &[String]) -> Option<Vec<String>> {
        if has_flag(args, &ANY) || has_flag(args, &REMOTE) || !self.interactive(args) {
            return None;
        }
        let mut out = args.to_vec();
        let at = out.iter().position(|a| a == "--").unwrap_or(out.len());
        out.splice(at..at, ["--session-id".to_owned(), new_uuid()?]);
        Some(out)
    }

    fn find(&self, pod: &PodView) -> Result<Option<Info>, FindError> {
        // a new worktree folder cryopod does not know, or a session not in the local store
        if has_flag(&pod.args, &["-w", "--worktree"]) || has_flag(&pod.args, &REMOTE) {
            return Ok(None);
        }
        if pod.unknown_resume {
            return Err(FindError::Ambiguous(
                "this pod resumed a copilot session by name, prefix or position, so cryopod cannot tell which one it is; start it with the session id to freeze it".into(),
            ));
        }
        let sid = pod.recorded_id().to_owned();
        if sid.is_empty() {
            return Ok(None);
        }
        // `--config-dir` sets COPILOT_HOME for that run
        let home = match named(&pod.args, &["--config-dir"]) {
            Named::Absent => pod.home.clone().or_else(|| self.0.home()),
            // a `~` the shell left unexpanded: copilot's own reading of it is unknown
            Named::Id(d) if d.starts_with('~') => return Ok(None),
            Named::Id(d) => Some(clean_path(&Path::new(&pod.cwd).join(d))),
            Named::Unnamed => return Ok(None),
        };
        let Some(home) = home else {
            return Ok(None);
        };
        let state = home.join("session-state");
        for dir in list(&state, |n| n != sid) {
            if pod
                .pids()
                .any(|p| dir.join(format!("inuse.{p}.lock")).exists())
            {
                let other = dir
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                return Err(FindError::Ambiguous(format!(
                    "this pod's copilot also holds session {other} (a /new, /resume or /fork); cryopod cannot tell which session is in front"
                )));
            }
        }
        // the pod's process must hold the session: its lock proves the id is the one open
        let mine = state.join(&sid);
        if !pod
            .pids()
            .any(|p| mine.join(format!("inuse.{p}.lock")).exists())
        {
            return Ok(None);
        }
        let active = fs::metadata(mine.join("events.jsonl"))
            .and_then(|m| m.modified())
            .ok();
        Ok(Some(Info {
            sid,
            active,
            ..Info::default()
        }))
    }

    fn resume_argv(&self, name: &str, args: &[String], info: &Info) -> Vec<String> {
        let mut out = vec![name.to_owned()];
        out.extend(self.0.clean(args, &HashSet::new(), Positionals::Drop));
        out.extend(["--session-id".to_owned(), info.sid.clone()]);
        out
    }
}
