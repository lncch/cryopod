//! Moves agents that already run in herdr or tmux panes into pods, in place: stop the agent,
//! then type `cryopod run <resume command>` into the pane. Losing unsent typed text is the
//! worst failure, so anything not proven safe is skipped.

mod herdr;
mod screen;
#[cfg(test)]
mod tests;
mod tmux;

use std::collections::HashSet;
use std::env;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nix::sys::signal::{kill, Signal};
use nix::unistd::{getpid, getuid, Pid};

use crate::agents::{self, Agent, FindError, Info, PodView};
use crate::cli::{look_path, look_path_in};
use crate::pod::safety::ago;
use crate::procs::{self, Table};
use crate::state;

/// The agent has been quiet this long before adopt touches it.
const MIN_IDLE: Duration = Duration::from_mins(2);
/// A shell older than this under the agent may still run a background command.
const BG_MIN: Duration = Duration::from_secs(15);
/// How long Apply waits for a stopped agent to exit before it gives up (and types nothing).
const EXIT_WAIT: Duration = Duration::from_secs(20);

/// Why a candidate is left alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Skip {
    /// The agent already runs in a pod.
    UnderPod,
    /// The screen cannot be checked; `--include-unverified` waives it.
    Unverified,
    /// An agent in a plain terminal tab; `Mux::Terminal` has this.
    PlainTab,
    Other(String),
}

impl Skip {
    fn other(why: impl Into<String>) -> Skip {
        Skip::Other(why.into())
    }

    pub(crate) fn text(&self) -> &str {
        match self {
            Skip::UnderPod => "already under a pod",
            Skip::Unverified => "cannot check for unsent text",
            Skip::PlainTab => "plain terminal tab: cannot type into it from outside",
            Skip::Other(s) => s,
        }
    }
}

impl fmt::Display for Skip {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.text())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mux {
    Herdr,
    Tmux,
    /// An agent outside every herdr and tmux pane: listed, never touched.
    Terminal,
}

impl Mux {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Mux::Herdr => "herdr",
            Mux::Tmux => "tmux",
            Mux::Terminal => "terminal",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub(crate) mux: Mux,
    pub(crate) pane: String,
    pub(crate) pid: i32,
    pub(crate) agent: String,
    pub(crate) argv: Vec<String>,
    /// When known.
    pub(crate) cwd: String,
    /// Why this one is left alone; `None` when safe to adopt.
    pub(crate) skip: Option<Skip>,
    /// What `apply` types into the pane.
    pub(crate) command: String,
}

impl Candidate {
    fn skipped(mut self, why: Skip) -> Candidate {
        self.skip = Some(why);
        self
    }
}

/// One agent process a multiplexer showed us.
#[derive(Clone, Debug)]
struct Pane {
    id: String,
    pid: i32,
    name: String,
    argv: Vec<String>,
    cwd: String,
}

/// Whether a dry run or the real thing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Run {
    DryRun,
    Apply,
}

/// Whether agents whose screen cannot be checked are adopted too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verify {
    Strict,
    IncludeUnverified,
}

type InMuxOrAgent = Box<dyn Fn(&Table, i32) -> bool>;

type IsForeground = Box<dyn Fn(i32) -> io::Result<bool>>;

type FindInfo = Box<dyn Fn(&dyn Agent, &PodView) -> Result<Option<Info>, FindError>>;

/// The adopt machinery with its outside world in fields, so tests can swap the session store,
/// `PATH` and the typed executable without touching the process environment.
pub(crate) struct Adopter {
    /// `PATH` for finding herdr, tmux, lsof and the agents; `None`: the process's own.
    path: Option<OsString>,
    state_dir: PathBuf,
    find_info: FindInfo,
    /// How the typed command starts; empty: the executable cannot be found.
    cryopod_cmd: Box<dyn Fn() -> String>,
    /// Whether pid sits under a tmux/herdr server (a pane) or under another agent (a subagent).
    in_mux_or_agent: InMuxOrAgent,
    /// Whether pid is its terminal's foreground program (tmux panes are checked with it).
    is_foreground: IsForeground,
    exit_wait: Duration,
}

/// What `adapter` may know about an agent running in `pane` that cryopod did not start.
fn pane_view(adapter: &dyn Agent, pane: &Pane, table: &Table, args: &[String]) -> PodView {
    PodView {
        child: pane.pid,
        child_tree: table.descendants(pane.pid),
        cwd: pane.cwd.clone(),
        started: procs::start_time(table, pane.pid).unwrap_or(UNIX_EPOCH),
        recorded: adapter.recorded_id(args),
        home: None,
        rivals: agents::rivals(
            &state::list().unwrap_or_default(),
            adapter.name(),
            &pane.cwd,
            0,
        ),
        unknown_resume: adapter.resumes_unnamed(args),
        // what was typed before cryopod adopted the pane is unknown
        prompt_since: None,
        args: args.to_vec(),
    }
}

impl Adopter {
    pub(crate) fn real() -> Adopter {
        Adopter {
            path: None,
            state_dir: state::state_dir(),
            find_info: Box::new(|a, v| a.find(v)),
            cryopod_cmd: Box::new(|| abs_cryopod(None)),
            in_mux_or_agent: Box::new(in_mux_or_agent),
            is_foreground: Box::new(procs::foreground),
            exit_wait: EXIT_WAIT,
        }
    }

    fn resolve(&self, name: &str) -> Option<PathBuf> {
        match &self.path {
            Some(p) => look_path_in(name, p),
            None => look_path(name),
        }
    }

    /// Runs `prog args` with stdin closed and returns its output; a failed start is an error,
    /// a nonzero exit is not (the caller reads the status).
    fn output(&self, prog: &str, args: &[&str]) -> io::Result<Output> {
        let bin = self
            .resolve(prog)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("{prog}: not found")))?;
        let mut cmd = Command::new(bin);
        cmd.args(args).stdin(Stdio::null());
        if let Some(p) = &self.path {
            cmd.env("PATH", p);
        }
        cmd.output()
    }

    /// Like [`Adopter::output`], but a nonzero exit is an error naming the command.
    fn stdout_of(&self, prog: &str, args: &[&str]) -> io::Result<Vec<u8>> {
        let out = self.output(prog, args)?;
        if out.status.success() {
            Ok(out.stdout)
        } else {
            Err(io::Error::other(format!(
                "{prog} {}: {}",
                args.join(" "),
                out.status
            )))
        }
    }

    fn panes(&self, mux: Mux, t: &Table) -> io::Result<Vec<Pane>> {
        match mux {
            Mux::Herdr => self.herdr_panes(),
            Mux::Tmux => self.tmux_panes(t),
            Mux::Terminal => Ok(Vec::new()),
        }
    }

    fn read(&self, mux: Mux, id: &str) -> io::Result<String> {
        let out = match mux {
            Mux::Herdr => self.herdr_read(id)?,
            Mux::Tmux => self.tmux_read(id)?,
            Mux::Terminal => return Err(io::Error::other("no screen to read")),
        };
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    fn type_into(&self, mux: Mux, id: &str, cmd: &str) -> io::Result<()> {
        match mux {
            Mux::Herdr => self.herdr_type(id, cmd),
            Mux::Tmux => self.tmux_type(id, cmd),
            Mux::Terminal => Err(io::Error::other("cannot type into a plain terminal tab")),
        }
    }

    /// Lists every agent pane in herdr and tmux, with a skip reason for each one it must leave
    /// alone. A multiplexer that fails is reported on `warn` and left out.
    pub(crate) fn find(&self, warn: &mut dyn Write) -> io::Result<Vec<Candidate>> {
        let t = procs::snapshot()?;
        let me = t.ancestors(i32::try_from(std::process::id()).unwrap_or(0));
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for mux in [Mux::Herdr, Mux::Tmux] {
            if self.resolve(mux.name()).is_none() {
                continue;
            }
            let panes = match self.panes(mux, &t) {
                Ok(p) => p,
                Err(e) => {
                    let _ = writeln!(warn, "cryopod: {}: {e}", mux.name());
                    continue;
                }
            };
            for p in panes {
                if seen.insert(p.pid) {
                    out.push(self.evaluate(mux, &p, &t, &me));
                }
            }
        }
        out.extend(self.plain_tabs(&t, &me, &seen));
        Ok(out)
    }

    /// Skips that depend only on where the agent runs: under a pod, in this very session, or
    /// not in front in its tmux pane.
    fn where_skip(&self, mux: Mux, pane: &Pane, table: &Table, me: &HashSet<i32>) -> Option<Skip> {
        match under_pod(table, pane.pid) {
            Ok(true) => return Some(Skip::UnderPod),
            Err(_) => return Some(Skip::other("cannot tell if it is under a pod")),
            Ok(false) => {}
        }
        if me.contains(&pane.pid) {
            return Some(Skip::other("this is the session running cryopod"));
        }
        // herdr lists only foreground processes; a tmux pane may hold a backgrounded or stopped
        // agent, and the typed command would land in whatever runs in front.
        if mux == Mux::Tmux && !matches!((self.is_foreground)(pane.pid), Ok(true)) {
            return Some(Skip::other(
                "not the pane's foreground program (it may be in the background or stopped)",
            ));
        }
        None
    }

    fn evaluate(&self, mux: Mux, pane: &Pane, table: &Table, me: &HashSet<i32>) -> Candidate {
        let mut cand = Candidate {
            mux,
            pane: pane.id.clone(),
            pid: pane.pid,
            agent: pane.name.clone(),
            argv: pane.argv.clone(),
            cwd: pane.cwd.clone(),
            skip: None,
            command: String::new(),
        };
        if let Some(skip) = self.where_skip(mux, pane, table, me) {
            return cand.skipped(skip);
        }
        let Some(adapter) = self
            .resolve(&pane.name)
            .and_then(|bin| agents::new(&pane.name, &bin, &self.state_dir))
        else {
            return cand.skipped(Skip::other("agent not supported or not on PATH"));
        };
        let args: Vec<String> = pane.argv.iter().skip(1).cloned().collect();
        let view = pane_view(&*adapter, pane, table, &args);
        let info = match (self.find_info)(&*adapter, &view) {
            Err(e @ FindError::Ambiguous(_)) => {
                return cand.skipped(Skip::other(format!("session id ambiguous: {e}")));
            }
            Err(e) => return cand.skipped(Skip::other(format!("session id unknown: {e}"))),
            Ok(None) => return cand.skipped(Skip::other("session id unknown")),
            Ok(Some(info)) => info,
        };
        if info.pinned {
            let why = if info.pinned_why.is_empty() {
                "the agent holds something a restart would break"
            } else {
                &info.pinned_why
            };
            return cand.skipped(Skip::other(why));
        }
        if info.busy_known && info.busy {
            return cand.skipped(Skip::other("the agent is busy"));
        }
        let idle = info.active.map_or(Duration::MAX, |at| {
            SystemTime::now().duration_since(at).unwrap_or_default()
        });
        if idle < MIN_IDLE {
            return cand.skipped(Skip::other(format!("used {} ago", ago(idle))));
        }
        let n = table.busy_shells(pane.pid, BG_MIN).len();
        if n > 0 {
            return cand.skipped(Skip::other(format!(
                "{n} background command(s) still running"
            )));
        }
        let n = table.agent_children(pane.pid, &agents::names()).len();
        if n > 0 {
            return cand.skipped(Skip::other(format!("{n} subagent(s) still running")));
        }
        let mut parts = adapter.resume_argv(&pane.name, &args, &info);
        if parts
            .iter()
            .any(|x| x.chars().any(|r| r < '\x20' || r == '\x7f'))
        {
            return cand.skipped(Skip::other("arguments contain control characters"));
        }
        for x in &mut parts {
            *x = shell_quote(x);
        }
        let bin0 = (self.cryopod_cmd)();
        if bin0.is_empty() {
            return cand.skipped(Skip::other("cannot find the cryopod executable"));
        }
        cand.command = format!("{bin0} run {}", parts.join(" "));
        if mux == Mux::Terminal {
            cand.skip = Some(Skip::PlainTab);
        } else if pane.name == "claude" {
            match self.read(mux, &pane.id) {
                Err(e) => return cand.skipped(Skip::other(format!("cannot read the screen: {e}"))),
                Ok(scr) if !screen::prompt_empty(&scr) => {
                    return cand.skipped(Skip::other("may have unsent text"));
                }
                Ok(_) => {}
            }
        } else {
            cand.skip = Some(Skip::Unverified);
        }
        cand
    }

    /// Agent processes outside every herdr/tmux pane and outside pods. They cannot be typed
    /// into, so each is listed with the command to run after stopping it by hand.
    fn plain_tabs(&self, t: &Table, me: &HashSet<i32>, seen: &HashSet<i32>) -> Vec<Candidate> {
        let names = agents::names();
        let mut out = Vec::new();
        for pid in t.pids() {
            let Some(comm) = t.get(pid).map(|p| p.comm.as_str()) else {
                continue;
            };
            if !names.contains(&comm) || seen.contains(&pid) || (self.in_mux_or_agent)(t, pid) {
                continue;
            }
            let argv = match procs::argv(pid) {
                Ok(a) if !a.is_empty() => std::iter::once(comm.to_owned())
                    .chain(a.into_iter().skip(1))
                    .collect(),
                _ => vec![comm.to_owned()],
            };
            let pane = Pane {
                id: "-".to_owned(),
                pid,
                name: comm.to_owned(),
                argv,
                cwd: self.cwd_of(pid),
            };
            let c = self.evaluate(Mux::Terminal, &pane, t, me);
            if c.skip != Some(Skip::UnderPod) {
                out.push(c); // a pod is named like its agent; it is not an agent to adopt
            }
        }
        out.sort_by_key(|c| c.pid);
        out
    }

    pub(crate) fn cwd_of(&self, pid: i32) -> String {
        let Ok(out) = self.stdout_of("lsof", &["-a", "-d", "cwd", "-Fn", "-p", &pid.to_string()])
        else {
            return String::new();
        };
        String::from_utf8_lossy(&out)
            .split('\n')
            .find_map(|l| l.strip_prefix('n'))
            .unwrap_or_default()
            .to_owned()
    }

    /// Stops the agent and types the command. If the agent does not exit it types nothing.
    pub(crate) fn apply(&self, c: &Candidate) -> Result<(), String> {
        let skip = c.skip.as_ref().map(Skip::text).unwrap_or_default();
        if c.command.is_empty() || (c.skip.is_some() && c.skip != Some(Skip::Unverified)) {
            return Err(format!("not adoptable: {skip}"));
        }
        if c.mux == Mux::Terminal {
            return Err(format!("unknown multiplexer {:?}", c.mux.name()));
        }
        // Look again right before the SIGTERM: since `find` the agent may have turned busy,
        // started a background command or subagent, been used, or (claude) got typed text.
        let t = procs::snapshot().map_err(|e| format!("cannot read the process table: {e}"))?;
        let pane = Pane {
            id: c.pane.clone(),
            pid: c.pid,
            name: c.agent.clone(),
            argv: c.argv.clone(),
            cwd: c.cwd.clone(),
        };
        let me = t.ancestors(getpid().as_raw());
        let now = self.evaluate(c.mux, &pane, &t, &me);
        if let Some(s) = now.skip.filter(|s| *s != Skip::Unverified) {
            return Err(s.to_string());
        }
        if now.command != c.command {
            return Err(format!(
                "the session changed since the check (now: {})",
                now.command
            ));
        }
        kill(Pid::from_raw(c.pid), Signal::SIGTERM).map_err(|e| format!("stop {}: {e}", c.pid))?;
        let end = Instant::now() + self.exit_wait;
        while alive(c.pid) {
            if Instant::now() > end {
                return Err(format!(
                    "{} (pid {}) did not exit in {}s; nothing was typed",
                    c.agent,
                    c.pid,
                    self.exit_wait.as_secs()
                ));
            }
            sleep(Duration::from_millis(50));
        }
        self.type_into(c.mux, &c.pane, &format!(" {}", c.command))
            .map_err(|e| format!("agent stopped; type this yourself: {}  ({e})", c.command))
    }

    /// Prints what happens to each candidate and, unless a dry run, adopts the safe ones.
    /// Plain terminal tabs are listed last with the command to run. Returns the exit code:
    /// 1 if any adoption failed.
    pub(crate) fn report(
        &self,
        cs: &[Candidate],
        run: Run,
        verify: Verify,
        w: &mut dyn Write,
    ) -> i32 {
        if cs.is_empty() {
            let _ = writeln!(w, "No agents found.");
            return 0;
        }
        let mut code = 0;
        let mut plain = Vec::new();
        for c in cs {
            let who = format!("  {} {} {} (pid {})", c.mux.name(), c.pane, c.agent, c.pid);
            let waived = c.skip == Some(Skip::Unverified) && verify == Verify::IncludeUnverified;
            match &c.skip {
                _ if c.mux == Mux::Terminal => plain.push(c),
                Some(why) if !waived => {
                    let _ = writeln!(w, "{who}: skipped, {why}");
                }
                _ if run == Run::DryRun => {
                    let _ = writeln!(w, "{who}: would adopt: {}", c.command);
                }
                _ => match self.apply(c) {
                    Err(e) => {
                        let _ = writeln!(w, "{who}: failed, {e}");
                        code = 1;
                    }
                    Ok(()) => {
                        let _ = writeln!(w, "{who}: adopted");
                    }
                },
            }
        }
        if !plain.is_empty() {
            let _ = writeln!(
                w,
                "Plain terminal tabs (cryopod cannot type into these; quit the agent, then run the command there):"
            );
            for c in plain {
                let cwd = if c.cwd.is_empty() {
                    String::new()
                } else {
                    format!(", in {}", c.cwd)
                };
                match &c.skip {
                    Some(Skip::PlainTab | Skip::Unverified) => {
                        let _ = writeln!(w, "  {} (pid {}{cwd}): {}", c.agent, c.pid, c.command);
                    }
                    other => {
                        let why = other.as_ref().map(Skip::text).unwrap_or_default();
                        let _ =
                            writeln!(w, "  {} (pid {}{cwd}): not safe now, {why}", c.agent, c.pid);
                    }
                }
            }
        }
        code
    }
}

fn alive(pid: i32) -> bool {
    kill(Pid::from_raw(pid), None).is_ok()
}

/// Whether pid sits under a tmux/herdr server (a pane) or under another agent (a subagent).
fn in_mux_or_agent(t: &Table, pid: i32) -> bool {
    t.ancestors(pid).into_iter().any(|a| {
        let comm = t.get(a).map_or("", |p| p.comm.as_str());
        (a != pid && agents::names().contains(&comm))
            || comm.starts_with("tmux")
            || comm.starts_with("herdr")
    })
}

/// Pid or any ancestor was started from the cryopod executable (a pod). Pods re-exec as
/// argv[0]=<agent>, so argv and comm lie; the executable file does not. An unreadable
/// executable is an error: the caller must not treat that as "not a pod".
pub(crate) fn under_pod(t: &Table, pid: i32) -> io::Result<bool> {
    let mut unknown = None;
    for p in t.ancestors(pid) {
        match procs::exec_path(p) {
            Ok(path) if path.file_name() == Some(OsStr::new("cryopod")) => return Ok(true),
            Ok(_) => {}
            // Pods run as the current user, so another user's process (login, launchd) cannot
            // be one. A pid missing from the table has no known owner: fail closed.
            Err(_) if t.get(p).is_some_and(|r| r.uid != getuid().as_raw()) => {}
            Err(e) => unknown = Some(e),
        }
    }
    unknown.map_or(Ok(false), Err)
}

/// How the typed command starts: the absolute path of this executable, because the pane's
/// shell may not have cryopod on `PATH` (the agent would die and nothing would resume). Empty
/// when the executable cannot be found.
fn abs_cryopod(path: Option<&OsStr>) -> String {
    let Ok(exe) = env::current_exe() else {
        return String::new();
    };
    let mut exe = fs::canonicalize(&exe).unwrap_or(exe);
    // Prefer the PATH entry (e.g. /opt/homebrew/bin/cryopod) when it is this same file: the
    // resolved path (a Cellar/<version> dir) disappears on `brew upgrade`.
    let found = match path {
        Some(p) => look_path_in("cryopod", p),
        None => look_path("cryopod"),
    };
    if let Some(lp) = found {
        let abs = agents::clean_path(&lp);
        if fs::canonicalize(&abs).is_ok_and(|r| r == exe) {
            exe = abs;
        }
    }
    match exe.to_str() {
        Some(s) if Path::new(s).exists() => shell_quote(s),
        _ => String::new(),
    }
}

/// Quotes `s` for a POSIX shell unless it is plain.
fn shell_quote(s: &str) -> String {
    let plain = !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c));
    if plain {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}
