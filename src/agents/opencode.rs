//! opencode and its fork Kilo Code: `<agent> session list --format json`, run in the pod's folder.

use std::collections::HashSet;
use std::env;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use serde::Deserialize;

use super::{
    born_after, clean_path, from_unix_ms_f64, null_as_default, pick, Agent, Base, FindError, Info,
    PodView,
};
use crate::help::{self, Positionals};

const LIST_TIMEOUT: Duration = Duration::from_secs(30);

/// The `Duration` is the `session list` deadline (a field so tests can shorten it); the `str`
/// names the env var that overrides the binary (a test hook).
pub(super) struct OpenCode(pub(super) Base, pub(super) Duration, &'static str);

impl OpenCode {
    pub(super) fn new(bin: &Path, state_dir: &Path) -> OpenCode {
        let mut b = Base::new("opencode", bin, state_dir);
        b.drop = HashSet::from(["-c", "--continue", "-s", "--session", "--fork", "--prompt"]);
        OpenCode(b, LIST_TIMEOUT, "CRYOPOD_OPENCODE_BIN")
    }

    /// Kilo Code CLI, an opencode fork with the same session list and flags.
    pub(super) fn kilo(bin: &Path, state_dir: &Path) -> OpenCode {
        let mut b = Base::new("kilo", bin, state_dir);
        b.drop = HashSet::from([
            "-c",
            "--continue",
            "-s",
            "--session",
            "--fork",
            "--cloud-fork",
            "--prompt",
        ]);
        OpenCode(b, LIST_TIMEOUT, "CRYOPOD_KILO_BIN")
    }
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
struct Session {
    #[serde(deserialize_with = "null_as_default")]
    id: String,
    #[serde(deserialize_with = "null_as_default")]
    title: String,
    #[serde(deserialize_with = "null_as_default")]
    directory: String,
    #[serde(deserialize_with = "null_as_default")]
    created: f64,
    #[serde(deserialize_with = "null_as_default")]
    updated: f64,
}

/// Runs `cmd` and returns its stdout; `None` if it did not start, failed or did not finish
/// within `timeout` (then it is killed and reaped). The deadline covers the whole run, so a
/// child that closes stdout but never exits cannot hold the caller.
pub(super) fn output(mut cmd: Command, timeout: Duration) -> Option<Vec<u8>> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let buf = rx.recv_timeout(Duration::from_secs(1)).ok()?;
                return status.success().then_some(buf);
            }
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

impl Agent for OpenCode {
    fn base(&self) -> &Base {
        &self.0
    }

    fn recorded_id(&self, args: &[String]) -> Option<String> {
        for (i, a) in args.iter().enumerate() {
            let (name, val) = a.split_once('=').unwrap_or((a, ""));
            if name == "-s" || name == "--session" {
                let val = if val.is_empty() {
                    args.get(i + 1).map_or("", String::as_str)
                } else {
                    val
                };
                return Some(val.to_owned()).filter(|v| !v.is_empty());
            }
        }
        None
    }

    /// `-c` / `--continue` takes the last session, by position.
    fn resumes_unnamed(&self, args: &[String]) -> bool {
        args.iter().any(|a| a == "-c" || a == "--continue")
    }

    fn find(&self, pod: &PodView) -> Result<Option<Info>, FindError> {
        let bin = env::var_os(self.2)
            .filter(|v| !v.is_empty())
            .map_or_else(|| self.0.bin.clone(), Into::into);
        let mut cmd = Command::new(bin);
        cmd.args(["session", "list", "--format", "json", "-n", "50"])
            .current_dir(&pod.cwd);
        // opencode not runnable, or unreadable output: no session to report.
        let Some(out) = output(cmd, self.1) else {
            return Ok(None);
        };
        let rows: Vec<Session> = if out.trim_ascii().is_empty() {
            Vec::new()
        } else {
            match serde_json::from_slice::<Option<Vec<Session>>>(&out) {
                Ok(rows) => rows.unwrap_or_default(),
                Err(_) => return Ok(None),
            }
        };
        let mut folder = pod.cwd.clone();
        if let Some(first) = help::positionals(&pod.args, &self.0.help(&[]).flags).first() {
            let p = Path::new(&pod.cwd).join(first); // an absolute `first` replaces the folder
            folder = clean_path(&p).to_string_lossy().into_owned();
        }
        let recorded = pod.recorded_id();
        let floor = born_after(pod.started);
        let born = |s: &Session| from_unix_ms_f64(s.created).is_some_and(|t| t >= floor);
        let fresh = rows
            .iter()
            .filter(|s| s.directory == folder && born(s))
            .cloned()
            .collect();
        let rec = (!recorded.is_empty())
            .then(|| rows.iter().find(|s| s.id == recorded).cloned())
            .flatten();
        Ok(pick(
            fresh,
            rec,
            pod,
            |s| &s.id,
            |s| from_unix_ms_f64(s.created),
            self.name(),
        )?
        .map(|s| Info {
            active: from_unix_ms_f64(s.updated).or(Some(SystemTime::UNIX_EPOCH)),
            sid: s.id,
            title: s.title,
            ..Info::default()
        }))
    }

    fn resume_argv(&self, name: &str, args: &[String], info: &Info) -> Vec<String> {
        let mut out = vec![name.to_owned()];
        // opencode's positional is a project folder, not a prompt: keep it.
        out.extend(self.0.clean(args, &HashSet::new(), Positionals::Keep));
        out.extend(["-s".to_owned(), info.sid.clone()]);
        out
    }
}
