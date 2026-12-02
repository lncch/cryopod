//! One adapter per supported AI agent: it finds the pod's session, says whether the agent is
//! busy, and builds the resume command. A wrong session id thaws the user into the wrong chat,
//! so when two sessions could be the pod's, the adapters refuse to guess.

mod auggie;
mod claude;
mod codex;
mod copilot;
mod crush;
mod cursor;
mod droid;
mod gemini;
mod goose;
mod grok;
mod hermes;
mod kimi;
mod md5;
mod opencode;
mod openhands;
mod qwen;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::env;
use std::fmt;
use std::fmt::Write as _;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::types::Value;
use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;

use crate::help::{self, Help};
use crate::procs::Table;
use crate::state::Pod;

/// What an adapter may know about the pod.
#[derive(Clone, Debug)]
pub(crate) struct PodView {
    pub(crate) child: i32,
    pub(crate) child_tree: Vec<i32>,
    pub(crate) cwd: String,
    pub(crate) started: SystemTime,
    pub(crate) args: Vec<String>,
    /// The session id the agent was told to resume, if any.
    pub(crate) recorded: Option<String>,
    /// Overrides the agent's home folder.
    pub(crate) home: Option<PathBuf>,
    /// Other live pods of this agent in this folder: a new session there may be theirs.
    pub(crate) rivals: Vec<Rival>,
    /// The agent was told to resume a session by position (`--last`, `latest`, `-c`).
    pub(crate) unknown_resume: bool,
    /// The first key of this agent run, once its input may have sent a prompt (an Enter on a
    /// line that was not pristine, or a sequence cryopod does not know); `None`: no prompt yet,
    /// or unknown (an adopted pane). A session the agent writes only on a prompt cannot be the
    /// pod's if it was born before the first key, nor at all while no prompt may have been sent:
    /// it is another run's, like a one-shot `crush run` in a script.
    pub(crate) prompt_since: Option<SystemTime>,
}

/// The other pods of `agent` in `cwd` among `pods` (pod `me` left out). Claude's session id is
/// exact, so its pods need none. Crush and auggie keep sessions per project (the nearest
/// `.crush`, the git root), so a pod anywhere in the same project is a rival. A pod started
/// with a flag that moves its folder or store (`hermes --in DIR`, `crush -D DIR`) works where
/// its pod file does not say, so it counts in every folder. A file whose pid `table` shows was
/// reused (a pod that died without cleanup) is none.
pub(crate) fn rivals(pods: &[Pod], agent: &str, cwd: &str, me: i32, table: &Table) -> Vec<Rival> {
    if agent == "claude" {
        return Vec::new();
    }
    let here = scope(agent, cwd);
    pods.iter()
        .filter(|o| {
            let elsewhere = has_flag(&o.args, elsewhere_flags(agent));
            o.id != me
                && o.agent == agent
                && (elsewhere || scope(agent, &o.cwd) == here)
                && !reused(o, table)
        })
        .map(|o| Rival {
            id: o.id,
            // unknown start: it may predate any session
            started: o.started.map_or(UNIX_EPOCH, SystemTime::from),
            sid: o.sid.clone(),
            frozen: o.state == "frozen",
        })
        .collect()
}

/// How much later than a pod file's agent run its pid's process may have started and still be
/// that pod: `ps` gives whole seconds, and the clock may be stepped meanwhile.
const REUSE_SLACK: Duration = Duration::from_secs(60);

/// A pod process always starts before its agent run, so a live pid whose process started well
/// after the pod file's `started` was reused: the file is a dead pod's (killed, or a reboot),
/// not a rival. A pid `ps` did not list (another user's, hidden) cannot be inspected and stays
/// a rival: the side that refuses.
fn reused(o: &Pod, table: &Table) -> bool {
    let (Some(proc_start), Some(started)) = (crate::procs::start_time(table, o.id), o.started)
    else {
        return false;
    };
    proc_start > SystemTime::from(started) + REUSE_SLACK
}

/// The flags after which `agent` works in, or keeps its sessions in, another folder than the
/// pod's own. Their adapters refuse such a pod; as a rival it counts everywhere.
fn elsewhere_flags(agent: &str) -> &'static [&'static str] {
    match agent {
        "hermes" => &["--in"],
        "crush" => &["-c", "--cwd", "-D", "--data-dir"],
        "auggie" => &[
            "-w",
            "--workspace-root",
            "--session-dir",
            "--worktree",
            "--discover-workspaces",
            "--augment-cache-dir",
        ],
        "cursor-agent" => &["--workspace", "-w", "--worktree"],
        "droid" => &["--cwd", "-w", "--worktree", "--worktree-dir"],
        _ => &[],
    }
}

/// The folder whose sessions `agent` in `cwd` shares a store with.
fn scope(agent: &str, cwd: &str) -> PathBuf {
    match agent {
        "crush" => nearest(cwd, |d| d.join(".crush").is_dir()),
        "auggie" => nearest(cwd, |d| d.join(".git").exists()),
        _ => PathBuf::from(cwd),
    }
}

/// The nearest folder from `cwd` up that passes `holds`; `cwd` itself when none does.
fn nearest(cwd: &str, holds: impl Fn(&Path) -> bool) -> PathBuf {
    let start = Path::new(cwd);
    start
        .ancestors()
        .find(|d| holds(d))
        .unwrap_or(start)
        .to_path_buf()
}

/// Another live pod of the same agent in the same folder, as its pod file shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Rival {
    pub(crate) id: i32,
    /// When its agent run started.
    pub(crate) started: SystemTime,
    /// The session it already identified as its own; empty when not yet known.
    pub(crate) sid: String,
    /// Frozen: its session is fixed until it thaws. A running pod's `sid` is only what its
    /// last check saw.
    pub(crate) frozen: bool,
}

impl PodView {
    /// The recorded id; an empty one counts as none.
    fn recorded_id(&self) -> &str {
        self.recorded.as_deref().unwrap_or_default()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "the four flags are separate facts the pod reads one by one"
)]
pub(crate) struct Info {
    pub(crate) sid: String,
    pub(crate) title: String,
    pub(crate) busy_known: bool,
    pub(crate) busy: bool,
    pub(crate) active: Option<SystemTime>,
    /// The session has no transcript yet, so there is nothing to resume.
    pub(crate) empty: bool,
    /// The agent holds something a freeze would break; `--force` does not skip it.
    pub(crate) pinned: bool,
    /// Shown to the user when `pinned`.
    pub(crate) pinned_why: String,
}

#[derive(Debug)]
pub(crate) enum FindError {
    /// More than one session could be the pod's; the text says which.
    Ambiguous(String),
    Io(io::Error),
    /// The agent's session store could not be read.
    Store(String),
}

impl fmt::Display for FindError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FindError::Ambiguous(why) => write!(f, "ambiguous: {why}"),
            FindError::Io(e) => e.fmt(f),
            FindError::Store(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for FindError {}

impl From<io::Error> for FindError {
    fn from(e: io::Error) -> FindError {
        FindError::Io(e)
    }
}

pub(crate) trait Agent: Send + Sync {
    fn base(&self) -> &Base;

    fn name(&self) -> &str {
        self.base().name
    }

    /// The agent's home folder: its env var, else a folder under `$HOME`.
    fn home(&self) -> Option<PathBuf> {
        self.base().home()
    }

    /// Whether `args` start an interactive session. A one-shot flag does not, nor does a
    /// subcommand named in the agent's `--help` (the agent may allow some, like codex `resume`).
    fn interactive(&self, args: &[String]) -> bool {
        self.base().interactive(args)
    }

    /// The session id the agent was told to resume.
    fn recorded_id(&self, _args: &[String]) -> Option<String> {
        None
    }

    /// Whether `args` resume a session without naming it (`codex resume --last`), so the pod
    /// cannot tell which session it holds.
    fn resumes_unnamed(&self, _args: &[String]) -> bool {
        false
    }

    /// The args for the pod's first start when the adapter names the new session itself (so
    /// its id is known exactly); `None` keeps the user's args. Never used on a thaw.
    fn preset_session(&self, _args: &[String]) -> Option<Vec<String>> {
        None
    }

    /// `Ok(None)`: nothing found (no store, no binary, no match).
    fn find(&self, pod: &PodView) -> Result<Option<Info>, FindError>;

    fn resume_argv(&self, name: &str, args: &[String], info: &Info) -> Vec<String>;
}

pub(crate) fn names() -> [&'static str; 16] {
    [
        "claude",
        "codex",
        "gemini",
        "opencode",
        "grok",
        "kilo",
        "qwen",
        "kimi",
        "hermes",
        "crush",
        "copilot",
        "cursor-agent",
        "goose",
        "droid",
        "auggie",
        "openhands",
    ]
}

/// `None` for an unsupported agent name.
pub(crate) fn new(name: &str, bin: &Path, state_dir: &Path) -> Option<Box<dyn Agent>> {
    Some(match name {
        "claude" => Box::new(claude::Claude::new(bin, state_dir)),
        "codex" => Box::new(codex::Codex::new(bin, state_dir)),
        "gemini" => Box::new(gemini::Gemini::new(bin, state_dir)),
        "opencode" => Box::new(opencode::OpenCode::new(bin, state_dir)),
        "grok" => Box::new(grok::Grok::new(bin, state_dir)),
        "kilo" => Box::new(opencode::OpenCode::kilo(bin, state_dir)),
        "qwen" => Box::new(qwen::Qwen::new(bin, state_dir)),
        "kimi" => Box::new(kimi::Kimi::new(bin, state_dir)),
        "hermes" => Box::new(hermes::Hermes::new(bin, state_dir)),
        "crush" => Box::new(crush::Crush::new(bin, state_dir)),
        "copilot" => Box::new(copilot::Copilot::new(bin, state_dir)),
        "cursor-agent" => Box::new(cursor::Cursor::new(bin, state_dir)),
        "goose" => Box::new(goose::Goose::new(bin, state_dir)),
        "droid" => Box::new(droid::Droid::new(bin, state_dir)),
        "auggie" => Box::new(auggie::Auggie::new(bin, state_dir)),
        "openhands" => Box::new(openhands::OpenHands::new(bin, state_dir)),
        _ => return None,
    })
}

type LoadHelp = Box<dyn Fn(&[&str]) -> Help + Send + Sync>;

/// What the four adapters share.
pub(crate) struct Base {
    name: &'static str,
    bin: PathBuf,
    /// Flags a resume must not repeat.
    drop: HashSet<&'static str>,
    /// Flags after which the agent answers and exits.
    oneshot: HashSet<&'static str>,
    /// Subcommands that still start a session.
    ok: HashSet<&'static str>,
    home_env: Option<&'static str>,
    /// Under `$HOME`; `None`: the agent has no home folder.
    home_dir: Option<&'static str>,
    load: LoadHelp,
}

impl Base {
    fn new(name: &'static str, bin: &Path, state_dir: &Path) -> Base {
        let (bin, state_dir) = (bin.to_path_buf(), state_dir.to_path_buf());
        Base {
            name,
            bin: bin.clone(),
            drop: HashSet::new(),
            oneshot: HashSet::from(["-h", "--help", "-v", "--version", "-V"]),
            ok: HashSet::new(),
            home_env: None,
            home_dir: None,
            load: Box::new(move |sub| help::load(&state_dir, &bin, sub)),
        }
    }

    fn home(&self) -> Option<PathBuf> {
        if let Some(v) = self
            .home_env
            .and_then(env::var_os)
            .filter(|v| !v.is_empty())
        {
            return Some(PathBuf::from(v));
        }
        let user = env::var_os("HOME").filter(|h| !h.is_empty())?;
        Some(Path::new(&user).join(self.home_dir?))
    }

    fn home_of(&self, pod: &PodView) -> Option<PathBuf> {
        pod.home.clone().or_else(|| self.home())
    }

    fn interactive(&self, args: &[String]) -> bool {
        let one_shot = args.iter().any(|a| {
            self.oneshot
                .contains(a.split_once('=').map_or(a.as_str(), |(n, _)| n))
        });
        if one_shot {
            return false;
        }
        let h = self.help(&[]);
        let first = help::positionals(args, &h.flags).into_iter().next();
        !first.is_some_and(|w| h.cmds.contains(&w) && !self.ok.contains(w.as_str()))
    }

    fn help(&self, sub: &[&str]) -> Help {
        (self.load)(sub)
    }

    /// The flags to start again with: the shared `drop` set plus `extra`.
    fn clean(
        &self,
        args: &[String],
        extra: &HashSet<&str>,
        mode: help::Positionals,
    ) -> Vec<String> {
        let mut drop: HashSet<&str> = self.drop.clone();
        drop.extend(extra);
        help::clean(args, &self.help(&[]).flags, &drop, mode)
    }

    /// Test seam: parse `text` instead of running the binary; a subcommand has one flag.
    #[cfg(test)]
    fn set_help(&mut self, text: &str, prog: &str) {
        let (text, prog) = (text.to_owned(), prog.to_owned());
        self.load = Box::new(move |sub| {
            if sub.is_empty() {
                help::parse(&text, &prog)
            } else {
                help::parse("Options:\n  -m, --model <MODEL>  m\n", &prog)
            }
        });
    }
}

/// Takes the one session born after the pod started; with several it refuses to guess.
/// A pod with a recorded session id keeps that one: a fresh session with another id may be a
/// second pod's chat in the same folder, so this refuses rather than resume the wrong chat.
/// Without a recorded id, a fresh session is this pod's only when no other pod in the folder
/// (a rival) could own it: one that started before the session was born (with the same slack
/// the rival itself would accept, as stores write whole seconds), unless it is frozen with a
/// different session. A running rival's sid is only what its last check saw, so it never
/// excuses it. A resume by position (`--last`) names no session, so it refuses too.
fn pick<T>(
    mut fresh: Vec<T>,
    recorded: Option<T>,
    pod: &PodView,
    id: impl Fn(&T) -> &str,
    born: impl Fn(&T) -> Option<SystemTime>,
    what: &str,
) -> Result<Option<T>, FindError> {
    if pod.unknown_resume {
        return Err(FindError::Ambiguous(format!(
            "this pod resumed a {what} session without its id (like --last, latest or -c), so cryopod cannot tell which one it is; start it with the session id to freeze it"
        )));
    }
    if fresh.len() > 1 {
        return Err(FindError::Ambiguous(format!(
            "{} {what} sessions started in this folder since this pod started; cryopod will not guess which one is this pod's",
            fresh.len()
        )));
    }
    let recorded_id = pod.recorded_id();
    if !recorded_id.is_empty() {
        if let Some(f) = fresh.first().filter(|f| id(f) != recorded_id) {
            return Err(FindError::Ambiguous(format!(
                "another {what} session ({}) started in this folder since this pod resumed {recorded_id}; cryopod will not guess which one is this pod's",
                id(f)
            )));
        }
        return Ok(recorded);
    }
    let Some(f) = fresh.pop() else {
        return Ok(None);
    };
    let b = born(&f);
    let owner = pod.rivals.iter().find(|r| {
        // only a frozen pod's sid is fixed; a running one may have moved to this session
        (!r.frozen || r.sid.is_empty() || r.sid == id(&f))
            && b.is_none_or(|b| born_after(r.started) <= b)
    });
    if let Some(r) = owner {
        return Err(FindError::Ambiguous(format!(
            "{what} session {} may belong to pod {} in this folder; cryopod will not guess",
            id(&f),
            r.id
        )));
    }
    Ok(Some(f))
}

/// For an agent that writes a session only after a prompt: the sessions born since the pod's
/// first key (`since`, from [`PodView::prompt_floor`], or the start when the args hold a prompt
/// or the agent writes its session at start), which may be its own. A session born after the
/// start but before that key is another run's, unless it was written after it: then the chat
/// may have switched to it, and this refuses. While no prompt may have been sent, or it is
/// unknown (an adopted pane), any session born since the start other than the recorded one
/// refuses: it may be the open chat.
fn after_first_key<T: Clone>(
    all: &[T],
    pod: &PodView,
    since: Option<SystemTime>,
    id: impl Fn(&T) -> &str,
    born: impl Fn(&T) -> Option<SystemTime>,
    written: impl Fn(&T) -> Option<SystemTime>,
    what: &str,
) -> Result<Vec<T>, FindError> {
    let floor = born_after(pod.started);
    let recorded = pod.recorded_id();
    let mut fresh = Vec::new();
    for s in all {
        let Some(b) = born(s).filter(|b| *b >= floor) else {
            continue;
        };
        if id(s) == recorded {
            continue;
        }
        match since {
            None => {
                return Err(FindError::Ambiguous(format!(
                    "{what} session {} started since this pod did, and cryopod has not seen a prompt sent in the pod; it will not guess",
                    id(s)
                )))
            }
            Some(k) if b >= k => fresh.push(s.clone()),
            Some(k) if written(s).is_some_and(|w| w >= k) => {
                return Err(FindError::Ambiguous(format!(
                    "{what} session {} started before your first key in this pod and was used after; the chat may have switched to it, so cryopod will not guess",
                    id(s)
                )))
            }
            Some(_) => {}
        }
    }
    Ok(fresh)
}

/// Go's `encoding/json` leaves the zero value for an explicit `null`; serde's `default` does not.
fn null_as_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

/// A session counts as new if it began just before the pod's clock started.
const SLACK: Duration = Duration::from_secs(2);

/// The earliest start that counts as "born after the pod started".
fn born_after(started: SystemTime) -> SystemTime {
    started.checked_sub(SLACK).unwrap_or(started)
}

fn unix_ms(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn from_unix_ms(ms: i64) -> SystemTime {
    u64::try_from(ms).map_or(UNIX_EPOCH, |ms| UNIX_EPOCH + Duration::from_millis(ms))
}

/// Milliseconds since the epoch as JSON writes them (a float); `None` if negative or absurd.
fn from_unix_ms_f64(ms: f64) -> Option<SystemTime> {
    let ms = ms.trunc();
    if !(0.0..9_007_199_254_740_992.0).contains(&ms) {
        return None;
    }
    // Turn the whole float into a u64 without a cast: read it as seconds, which converts
    // exactly for whole numbers below 2^53, and take the count back with as_secs().
    let ms = Duration::try_from_secs_f64(ms).ok()?.as_secs();
    UNIX_EPOCH.checked_add(Duration::from_millis(ms))
}

/// Go's `filepath.Clean` for the paths opencode reports: lexical, no symlinks.
pub(crate) fn clean_path(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir
                if matches!(out.components().next_back(), Some(Component::Normal(_))) =>
            {
                out.pop();
            }
            // `/..` is `/`; a leading `..` of a relative path stays.
            Component::ParentDir if out.has_root() => {}
            c => out.push(c),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

/// Seconds since the epoch as JSON or SQLite write them (a float); `None` if negative or absurd.
fn from_unix_secs_f64(secs: f64) -> Option<SystemTime> {
    from_unix_ms_f64(secs * 1000.0)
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

/// A random (version 4) UUID from the OS; `None` when `/dev/urandom` cannot be read.
fn new_uuid() -> Option<String> {
    let mut b = [0u8; 16];
    io::Read::read_exact(&mut std::fs::File::open("/dev/urandom").ok()?, &mut b).ok()?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex = b.iter().fold(String::new(), |mut s, x| {
        let _ = write!(s, "{x:02x}");
        s
    });
    Some(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

/// The words before `--`; everything after it is a prompt.
fn before_dashes(args: &[String]) -> &[String] {
    let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    &args[..end]
}

/// The flag name of word `a`: `--flag=value` gives `--flag`.
fn flag_name(a: &str) -> &str {
    a.split_once('=').map_or(a, |(n, _)| n)
}

/// `a` is an attached value or a bundle of short flags (`-rlatest`, `-yc`) that holds the
/// letter of one of the short flags in `names`. Without the agent's flag table cryopod cannot
/// tell a bundle from an attached value, so any such letter counts (the safe side: refuse).
/// Only a word with a letter right after the dash counts, so a prompt like "- run the tests"
/// is a value, while an attached value (`-rmy-chat`, `-D/Users/me/My Drive`) holds its flag.
fn in_cluster(a: &str, names: &[&str]) -> bool {
    let name = flag_name(a);
    let shaped = name.as_bytes().get(1).is_some_and(u8::is_ascii_alphabetic);
    name.len() > 2
        && shaped
        && name.starts_with('-')
        && !name.starts_with("--")
        && names
            .iter()
            .filter_map(|n| n.strip_prefix('-').filter(|l| l.len() == 1))
            .any(|l| name[1..].contains(l))
}

/// Whether one of `names` is given before `--`: `--flag`, `--flag=value`, or a short one inside
/// a cluster (`-yc` holds `-c`).
fn has_flag(args: &[String], names: &[&str]) -> bool {
    before_dashes(args)
        .iter()
        .any(|a| names.contains(&flag_name(a)) || in_cluster(a, names))
}

/// What a boolean switch like `--fork` says: on, off, or a value that names nothing for sure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Switch {
    Off,
    On,
    Unclear,
}

/// Reads the switches `names` before `--` as yargs does: `--fork`, `--fork true`, `--fork=true`
/// are on; `--fork false`, `--fork=false` and `--no-fork` are off; the last one given wins.
fn switch(args: &[String], names: &[&str]) -> Switch {
    let mut out = Switch::Off;
    let mut words = before_dashes(args).iter().peekable();
    while let Some(a) = words.next() {
        let (name, val) = a
            .split_once('=')
            .map_or((a.as_str(), None), |(n, v)| (n, Some(v)));
        let negated = name
            .strip_prefix("--no-")
            .is_some_and(|n| names.iter().any(|x| x.strip_prefix("--") == Some(n)));
        if negated {
            out = if val.is_none() {
                Switch::Off
            } else {
                Switch::Unclear
            };
            continue;
        }
        if !names.contains(&name) {
            continue;
        }
        out = match val {
            Some("true") => Switch::On,
            Some("false") => Switch::Off,
            Some(_) => Switch::Unclear,
            None => match words.next_if(|w| *w == "true" || *w == "false") {
                Some(w) if w == "false" => Switch::Off,
                _ => Switch::On,
            },
        };
    }
    out
}

/// What `args` say about a group of flags that name a session (like `-r`, `--resume`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Named<'a> {
    /// None of them is given.
    Absent,
    /// Given, but naming no one session: without a value (empty, last, or followed by a flag),
    /// inside a short cluster, or with two different values.
    Unnamed,
    /// Every time with this value.
    Id(&'a str),
}

/// Reads the flags `names` before `--`: `--flag=v` or `--flag v`.
fn named<'a>(args: &'a [String], names: &[&str]) -> Named<'a> {
    let args = before_dashes(args);
    let mut out = Named::Absent;
    let mut words = args.iter().peekable();
    while let Some(a) = words.next() {
        let v = if names.contains(&flag_name(a)) {
            match a.split_once('=') {
                Some((_, v)) => v,
                None => words
                    .next_if(|n| !n.starts_with('-'))
                    .map_or("", String::as_str),
            }
        } else if in_cluster(a, names) {
            ""
        } else {
            continue;
        };
        out = match out {
            Named::Absent if !v.is_empty() => Named::Id(v),
            Named::Id(f) if f == v => Named::Id(f),
            _ => Named::Unnamed,
        };
    }
    out
}

/// For agents (grok, qwen) whose resume flag names a session only by UUID (other values match
/// titles) and whose session-id flag names a new session: the recorded id, and whether the
/// args resume without one name. A fork (`--fork-session`) makes a new session, which the
/// born-after rule finds: neither.
fn uuid_resume(args: &[String], session_id: &[&str], resume: &[&str]) -> (Option<String>, bool) {
    match switch(args, &["--fork-session"]) {
        Switch::On => return (None, false),
        Switch::Unclear => return (None, true),
        Switch::Off => {}
    }
    let (new, old) = (named(args, session_id), named(args, resume));
    let cont = has_flag(args, &["-c", "--continue"]);
    let id = match (new, old, cont) {
        (Named::Id(v), Named::Absent, false) => Some(v.to_owned()),
        (Named::Absent, Named::Id(v), false) if is_uuid(v) => Some(v.to_owned()),
        _ => None,
    };
    let resumes = new != Named::Absent || old != Named::Absent || cont;
    let unnamed = resumes && id.is_none();
    (id, unnamed)
}

impl PodView {
    /// For an agent that writes a session only on a prompt: the earliest birth of a session
    /// this pod wrote, its first key (with the usual slack), once a prompt may have been sent;
    /// `None` before. When the pod's args hold a first prompt, the adapter uses the start.
    fn prompt_floor(&self) -> Option<SystemTime> {
        self.prompt_since.map(born_after)
    }

    /// The agent's pid, then every pid under it.
    fn pids(&self) -> impl Iterator<Item = i32> + '_ {
        std::iter::once(self.child).chain(self.child_tree.iter().copied())
    }
}

/// The only session id in `ids`; two different ones refuse.
fn only(ids: impl IntoIterator<Item = String>, what: &str) -> Result<Option<String>, FindError> {
    let mut ids: Vec<String> = ids.into_iter().collect();
    ids.sort();
    ids.dedup();
    if ids.len() > 1 {
        return Err(FindError::Ambiguous(format!(
            "this pod's {what} process claims {} sessions ({}); cryopod will not guess which one is open",
            ids.len(),
            ids.join(", ")
        )));
    }
    Ok(ids.pop())
}

/// One SQLite row by column name, as the agent's version of the schema has it.
#[derive(Clone, Debug)]
struct Row(HashMap<String, Value>);

impl Row {
    fn str(&self, k: &str) -> &str {
        match self.0.get(k) {
            Some(Value::Text(s)) => s,
            Some(Value::Blob(b)) => std::str::from_utf8(b).unwrap_or_default(),
            _ => "",
        }
    }

    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        reason = "f64 to i64 saturates, as Go's int64(f) did for a REAL column"
    )]
    fn num(&self, k: &str) -> i64 {
        match self.0.get(k) {
            Some(Value::Integer(i)) => *i,
            Some(Value::Real(f)) => *f as i64,
            _ => 0,
        }
    }

    /// `<col>_ms`, or `<col>` in seconds when the ms column is missing or zero.
    fn ms(&self, col: &str) -> i64 {
        match self.num(&format!("{col}_ms")) {
            0 => self.num(col).saturating_mul(1000),
            ms => ms,
        }
    }

    /// A column of seconds since the epoch (INTEGER or REAL); `None` when NULL or absent.
    fn secs(&self, k: &str) -> Option<SystemTime> {
        match self.0.get(k) {
            Some(Value::Integer(i)) => Some(from_unix_ms(i.saturating_mul(1000))),
            Some(Value::Real(f)) => from_unix_secs_f64(*f),
            _ => None,
        }
    }

    fn is_null(&self, k: &str) -> bool {
        matches!(self.0.get(k), None | Some(Value::Null))
    }
}

fn store(e: &rusqlite::Error) -> FindError {
    FindError::Store(e.to_string())
}

/// Opens an agent's database read-only, waiting up to 5 s for a writer.
fn open_ro(db: &Path) -> Result<Connection, FindError> {
    // A plain path with only READ_ONLY (no URI flag): a folder named with ?, # or % still opens.
    let con =
        Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| store(&e))?;
    con.busy_timeout(Duration::from_secs(5))
        .map_err(|e| store(&e))?;
    Ok(con)
}

fn rows(con: &Connection, sql: &str, params: impl rusqlite::Params) -> Result<Vec<Row>, FindError> {
    let mut stmt = con.prepare(sql).map_err(|e| store(&e))?;
    let cols: Vec<String> = stmt.column_names().map(str::to_owned).collect();
    let rows = stmt
        .query_map(params, |row| {
            cols.iter()
                .enumerate()
                .map(|(i, c)| Ok((c.clone(), row.get::<_, Value>(i)?)))
                .collect::<rusqlite::Result<HashMap<_, _>>>()
                .map(Row)
        })
        .map_err(|e| store(&e))?;
    rows.collect::<rusqlite::Result<_>>().map_err(|e| store(&e))
}

/// The sorted paths in `dir` whose file name passes `keep`; a missing or unreadable folder is empty.
fn list(dir: &Path, keep: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(&keep))
        .map(|e| e.path())
        .collect();
    out.sort();
    out
}
