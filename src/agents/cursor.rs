//! Cursor Agent (`cursor-agent`): each chat is a folder `<home>/chats/<md5(cwd)>/<chatId>/`
//! with a `meta.json` sidecar (written when the chat opens: born time, "has a conversation",
//! sub-agent mark) and, from the first message on, `store.db`. Nothing maps a process to its
//! chat, and `/new` or `/resume` switch chats inside one process, so the one chat born in the
//! pod's folder after it started is taken through `pick`, and an older chat touched since then
//! refuses.

use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::Deserialize;

use super::{
    born_after, elsewhere_flags, has_flag, is_uuid, list, md5, named, open_ro, pick, rows, Agent,
    Base, FindError, Info, Named, PodView,
};
use crate::help::{self, Positionals};

/// The root options of the shipped bundle (`src/root-program.ts`), hidden ones included, as a
/// commander help text; `--help` hides some, so it is not run. The commands that open the TUI
/// are `ok` in `Cursor::new`.
const FLAGS: &str = "Options:
  --api-key <key>
  -H, --header <header>
  -e, --endpoint <url>
  --output-format <format>
  --mode <mode>
  --resume [chatId]
  --model <model>
  --sandbox <mode>
  --workspace <path>
  --add-dir <path>
  --plugin-dir <path>
  -w, --worktree [name]
  --worktree-base <branch>
  --new-session-id <uuid>
  --auth-token <token>
  --website-url <url>
  --agent-endpoint <url>
  --base-url <url>
  --local-agent-api-key <key>
  --statsig-overrides <json>
  --http-version <v>
  --repo-endpoint <url>
  --repo-http-version <v>
  --background-shell-timeout <ms>
  --image <path>
  --dev-raw-model-slug <slug>
  --system-prompt <text>
  --conversation-history-file <path>
  --harness <name>
  --computer-use-coords <mode>
  --allowed-tools <list>
  --exclude-tools <list>
  --data-dir <path>
  --min-version <v>
  --conversation-group-id <id>

Commands:
  agent
  opus
  sonnet
  gpt5
  gpt-5
  ls
  resume
  persist
  login
  logout
  status
  whoami
  models
  about
  mcp
  plugin
  team
  bedrock
  update
  upgrade
  generate-rule
  rule
  install-shell-integration
  uninstall-shell-integration
  sandbox
  create-chat
  automations
  cloud
  env
  acp
  install
  set-channel
  get-channel
  record
  repaint-debug
  dev
  help
";

const RESUME: [&str; 1] = ["--resume"];
const NEW_ID: [&str; 1] = ["--new-session-id"];

pub(super) struct Cursor(pub(super) Base);

impl Cursor {
    pub(super) fn new(bin: &Path, state_dir: &Path) -> Cursor {
        let mut b = Base::new("cursor-agent", bin, state_dir);
        b.drop = HashSet::from([
            "--resume",
            "--continue",
            "--new-session-id",
            "-p",
            "--print",
        ]);
        b.oneshot.extend(["-p", "--print", "--list-models"]);
        // the chat commands: `agent` (and its model aliases), the `ls` picker, `resume` (latest)
        b.ok = HashSet::from(["agent", "opus", "sonnet", "gpt5", "gpt-5", "ls", "resume"]);
        b.load = Box::new(|_| help::parse(FLAGS, "cursor-agent"));
        Cursor(b)
    }

    /// The first word that is not a flag, before `--` (after it everything is a prompt).
    fn first_word(&self, args: &[String]) -> Option<String> {
        help::positionals(super::before_dashes(args), &self.0.help(&[]).flags)
            .into_iter()
            .next()
    }

    /// `ls` and `resume` pick a chat by picker or as the latest.
    fn by_position(&self, args: &[String]) -> bool {
        self.first_word(args)
            .is_some_and(|w| w == "ls" || w == "resume")
    }
}

/// `<chat>/meta.json`.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Meta {
    #[serde(rename = "createdAtMs")]
    created_at_ms: Option<f64>,
    #[serde(rename = "updatedAtMs")]
    updated_at_ms: Option<f64>,
    #[serde(rename = "hasConversation")]
    has_conversation: Option<bool>,
    #[serde(rename = "isSubagent")]
    is_subagent: Option<bool>,
    title: Option<String>,
    cwd: Option<String>,
}

/// Cursor's times are ms; it reads seconds and microseconds the same way.
fn ms_time(v: Option<f64>) -> Option<SystemTime> {
    let v = v?;
    let ms = if v < 1e11 {
        v * 1000.0
    } else if v > 1e14 {
        v / 1000.0
    } else {
        v
    };
    super::from_unix_ms_f64(ms)
}

#[derive(Clone)]
struct Chat {
    id: String,
    dir: PathBuf,
    born: Option<SystemTime>,
    updated: Option<SystemTime>,
    has: Option<bool>,
    title: String,
}

/// `CURSOR_CONFIG_DIR`, else `$XDG_CONFIG_HOME/cursor`, else `~/.cursor` (`cursor-config`).
fn config_dir() -> Option<PathBuf> {
    let set = |k: &str| env::var_os(k).filter(|v| !v.to_string_lossy().trim().is_empty());
    if let Some(d) = set("CURSOR_CONFIG_DIR") {
        return Some(PathBuf::from(d));
    }
    if let Some(x) = set("XDG_CONFIG_HOME") {
        return Some(Path::new(&x).join("cursor"));
    }
    let home = env::var_os("HOME").filter(|h| !h.is_empty())?;
    Some(Path::new(&home).join(".cursor"))
}

impl Agent for Cursor {
    fn base(&self) -> &Base {
        &self.0
    }

    fn home(&self) -> Option<PathBuf> {
        config_dir()
    }

    /// `--resume <uuid>` and `--new-session-id <uuid>` name a chat; other `--resume` values
    /// (`-1`, a title) and `--continue` do not.
    fn recorded_id(&self, args: &[String]) -> Option<String> {
        if has_flag(args, &["--continue"]) || self.by_position(args) {
            return None;
        }
        match (named(args, &RESUME), named(args, &NEW_ID)) {
            (Named::Id(v), Named::Absent) | (Named::Absent, Named::Id(v)) if is_uuid(v) => {
                Some(v.to_owned())
            }
            _ => None,
        }
    }

    fn resumes_unnamed(&self, args: &[String]) -> bool {
        let resumes = has_flag(args, &["--continue"])
            || named(args, &RESUME) != Named::Absent
            || self.by_position(args);
        resumes && self.recorded_id(args).is_none()
    }

    fn find(&self, pod: &PodView) -> Result<Option<Info>, FindError> {
        // another folder's bucket
        if has_flag(&pod.args, elsewhere_flags("cursor-agent")) {
            return Ok(None);
        }
        let Some(home) = pod.home.clone().or_else(config_dir) else {
            return Ok(None);
        };
        let bucket = home.join("chats").join(md5::hex(pod.cwd.as_bytes()));
        let floor = born_after(pod.started);
        let mut chats = Vec::new();
        for dir in list(&bucket, |_| true) {
            let id = dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_owned();
            if !dir.is_dir() || !is_uuid(&id) {
                continue;
            }
            let Some(meta) = fs::read(dir.join("meta.json"))
                .ok()
                .and_then(|d| serde_json::from_slice::<Meta>(&d).ok())
            else {
                // a chat folder whose sidecar cannot be read may be new: cannot tell
                let new = fs::metadata(&dir)
                    .and_then(|m| m.modified())
                    .map_or(true, |t| t >= floor);
                if new {
                    return Err(FindError::Ambiguous(format!(
                        "cursor-agent chat {id} in this folder has no readable meta.json; cryopod will not guess"
                    )));
                }
                continue;
            };
            let other_folder = meta.cwd.as_deref().is_some_and(|c| c != pod.cwd);
            if meta.is_subagent == Some(true) || other_folder {
                continue;
            }
            chats.push(Chat {
                id,
                born: ms_time(meta.created_at_ms),
                updated: ms_time(meta.updated_at_ms),
                has: meta.has_conversation,
                title: meta.title.unwrap_or_default(),
                dir,
            });
        }
        let recorded = pod.recorded_id();
        let is_new = |c: &Chat| c.born.is_some_and(|t| t >= floor);
        // an older chat used since the pod started: `/resume` in the TUI, or another process
        if let Some(old) = chats
            .iter()
            .find(|c| !is_new(c) && c.updated.is_some_and(|t| t >= floor) && c.id != recorded)
        {
            return Err(FindError::Ambiguous(format!(
                "cursor-agent chat {} in this folder was used since this pod started (a /resume, or another cursor-agent); cryopod cannot tell which chat this pod has open",
                old.id
            )));
        }
        let rec = chats
            .iter()
            .find(|c| !recorded.is_empty() && c.id == recorded)
            .cloned();
        let fresh = chats.iter().filter(|c| is_new(c)).cloned().collect();
        let Some(chat) = pick(fresh, rec, pod, |c| &c.id, |c| c.born, "cursor-agent")? else {
            return Ok(None);
        };
        let db = chat.dir.join("store.db");
        let blobs = if db.is_file() {
            let con = open_ro(&db)?;
            let n = rows(&con, "SELECT COUNT(*) AS n FROM blobs", [])?;
            n.first().map(|r| r.num("n"))
        } else {
            None
        };
        // Empty only when the sidecar says so and the store agrees; anything else unclear
        // refuses (a resume of an id with no store opens a new, empty chat under it).
        let empty = match (chat.has, blobs) {
            (Some(true), Some(n)) if n > 0 => false,
            (Some(false), None | Some(0)) => true,
            _ => return Ok(None),
        };
        Ok(Some(Info {
            active: chat
                .updated
                .or(chat.born)
                .or_else(|| fs::metadata(&chat.dir).and_then(|m| m.modified()).ok()),
            sid: chat.id,
            title: chat.title,
            empty,
            ..Info::default()
        }))
    }

    fn resume_argv(&self, name: &str, args: &[String], info: &Info) -> Vec<String> {
        let mut out = vec![name.to_owned()];
        // positionals are the chat command or the first prompt: never send a prompt twice
        out.extend(self.0.clean(args, &HashSet::new(), Positionals::Drop));
        if !info.empty {
            out.extend(["--resume".to_owned(), info.sid.clone()]);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn times_in_seconds_ms_and_microseconds_agree() {
        let ms = 1_764_000_000_000.0;
        let want = super::ms_time(Some(ms));
        assert!(want.is_some());
        assert_eq!(super::ms_time(Some(ms / 1000.0)), want);
        assert_eq!(super::ms_time(Some(ms * 1000.0)), want);
    }
}
