//! One JSON file per pod and a control socket per pod. The file and socket formats are the
//! v0.2.1 (Go) ones: running Go pods and Rust binaries must keep working together.

mod control;
mod gotime;
#[cfg(test)]
mod tests;

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use time::OffsetDateTime;

use crate::sys;
pub(crate) use control::{Reply, Request, Server};

/// One pod's file. Field names and order are v0.2.1's; unknown fields are ignored on read.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Pod {
    pub(crate) id: i32,
    pub(crate) agent: String,
    pub(crate) bin: String,
    pub(crate) name: String,
    pub(crate) cwd: String,
    pub(crate) home: String,
    pub(crate) tty: String,
    /// Go wrote `[]` for a running pod and `null` for a nil slice; both read as empty.
    #[serde(deserialize_with = "null_as_empty")]
    pub(crate) args: Vec<String>,
    pub(crate) child: i32,
    #[serde(with = "gotime")]
    pub(crate) started: Option<OffsetDateTime>,
    pub(crate) state: String,
    pub(crate) sid: String,
    pub(crate) title: String,
    pub(crate) mb: i64,
    #[serde(with = "gotime")]
    pub(crate) frozen_at: Option<OffsetDateTime>,
    /// Go wrote `null` until the pod froze, then the argv; empty is written as `null`.
    #[serde(deserialize_with = "null_as_empty", serialize_with = "empty_as_null")]
    pub(crate) resume: Vec<String>,
    pub(crate) why_awake: String,
    pub(crate) socket: String,
    /// When the pod was last used, refreshed on each tick, for list.
    #[serde(with = "gotime")]
    pub(crate) idle_since: Option<OffsetDateTime>,
    /// True when the user pinned this pod so it will not auto-freeze.
    #[serde(default, skip_serializing_if = "<&bool as std::ops::Not>::not")]
    pub(crate) pinned: bool,
}

/// Global auto-freeze pause state stored in `<state_dir>/paused`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PauseState {
    Active,
    PausedIndefinitely,
    PausedUntil(SystemTime),
}

impl PauseState {
    pub(crate) fn is_paused(self) -> bool {
        !matches!(self, PauseState::Active)
    }
}

fn null_as_empty<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    Ok(Option::deserialize(d)?.unwrap_or_default())
}

fn empty_as_null<S: Serializer>(v: &[String], s: S) -> Result<S::Ok, S::Error> {
    if v.is_empty() {
        s.serialize_none()
    } else {
        v.serialize(s)
    }
}

type Getenv<'a> = &'a dyn Fn(&str) -> Option<OsString>;

/// `$CRYOPOD_STATE`, else `$XDG_STATE_HOME/cryopod`, else `$HOME/.local/state/cryopod`.
/// Windows: `%LOCALAPPDATA%\cryopod`.
#[cfg(unix)]
fn state_dir_with(getenv: Getenv<'_>) -> PathBuf {
    if let Some(d) = getenv("CRYOPOD_STATE").filter(|d| !d.is_empty()) {
        return PathBuf::from(d);
    }
    if let Some(d) = getenv("XDG_STATE_HOME").filter(|d| !d.is_empty()) {
        return PathBuf::from(d).join("cryopod");
    }
    PathBuf::from(getenv("HOME").unwrap_or_default()).join(".local/state/cryopod")
}

#[cfg(windows)]
fn state_dir_with(getenv: Getenv<'_>) -> PathBuf {
    if let Some(d) = getenv("CRYOPOD_STATE").filter(|d| !d.is_empty()) {
        return PathBuf::from(d);
    }
    PathBuf::from(getenv("LOCALAPPDATA").unwrap_or_default()).join("cryopod")
}

/// Creates `dir` and its parents for the state files: private to the user on Unix. Windows
/// keeps the user's profile private already.
fn make_dir(dir: &Path) -> io::Result<()> {
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    b.mode(0o700);
    b.create(dir)
}

pub(crate) fn state_dir() -> PathBuf {
    state_dir_with(&|k| env::var_os(k))
}

#[cfg(test)]
pub(crate) fn pods_dir() -> PathBuf {
    state_dir().join("pods")
}

/// The state directory and the temp directory a pod's files and sockets live under. The free
/// functions use the process environment; tests build one over scratch directories.
#[derive(Clone, Debug)]
pub(crate) struct Store {
    state: PathBuf,
    #[cfg_attr(
        windows,
        expect(dead_code, reason = "only the Unix socket fallback reads it")
    )]
    tmp: PathBuf,
    /// Bounds reading a request only; handlers may run longer.
    pub(crate) read_deadline: Duration,
}

impl Store {
    pub(crate) fn new(state: PathBuf, tmp: PathBuf) -> Store {
        Store {
            state,
            tmp,
            read_deadline: Duration::from_secs(10),
        }
    }

    #[cfg(unix)]
    fn from_env() -> Store {
        let tmp = env::var_os("TMPDIR")
            .filter(|d| !d.is_empty())
            .map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
        Store::new(state_dir(), tmp)
    }

    #[cfg(windows)]
    fn from_env() -> Store {
        Store::new(state_dir(), env::temp_dir())
    }

    pub(crate) fn pods_dir(&self) -> PathBuf {
        self.state.join("pods")
    }

    pub(crate) fn pod_file(&self, id: i32) -> PathBuf {
        self.pods_dir().join(format!("{id}.json"))
    }

    /// macOS `sun_path` holds 104 bytes, so long state paths use a short dir in the temp dir.
    /// Windows keeps the socket next to the pod file.
    #[cfg(unix)]
    pub(crate) fn socket_path(&self, id: i32) -> PathBuf {
        let p = self.pods_dir().join(format!("{id}.sock"));
        if p.as_os_str().len() <= 100 {
            return p;
        }
        self.tmp
            .join(format!("cryopod-{}", nix::unistd::getuid()))
            .join(format!("{id}.sock"))
    }

    #[cfg(windows)]
    pub(crate) fn socket_path(&self, id: i32) -> PathBuf {
        self.pods_dir().join(format!("{id}.sock"))
    }

    /// The pod file's recorded socket, else the computed path.
    fn socket_for(&self, id: i32) -> PathBuf {
        match self.load(id) {
            Ok(p) if !p.socket.is_empty() => PathBuf::from(p.socket),
            _ => self.socket_path(id),
        }
    }

    /// Writes the pod file atomically: a unique temp file in the pods dir, then a rename. No
    /// fsync (Go had none): on macOS it is `F_FULLFSYNC`, milliseconds on the loop thread.
    pub(crate) fn save(&self, p: &Pod) -> io::Result<()> {
        let mut p = p.clone();
        if p.socket.is_empty() {
            p.socket = self.socket_path(p.id).to_string_lossy().into_owned();
        }
        let dir = self.pods_dir();
        make_dir(&dir)?;
        let json = serde_json::to_vec(&p).map_err(io::Error::other)?;
        let (tmp, mut f) = create_temp(&dir, p.id)?;
        let done = f.write_all(&json).and_then(|()| {
            drop(f);
            fs::rename(&tmp, self.pod_file(p.id))
        });
        if done.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        done
    }

    pub(crate) fn load(&self, id: i32) -> io::Result<Pod> {
        serde_json::from_slice(&fs::read(self.pod_file(id))?).map_err(io::Error::from)
    }

    pub(crate) fn remove(&self, id: i32) {
        let _ = fs::remove_file(self.socket_for(id));
        let _ = fs::remove_file(self.pod_file(id));
    }

    /// Live pods. Deletes the files of dead ones, even files it cannot parse (v0.1 left those
    /// behind). A live process's unreadable or foreign file is skipped quietly.
    pub(crate) fn list(&self) -> io::Result<Vec<Pod>> {
        let rd = match fs::read_dir(self.pods_dir()) {
            Ok(rd) => rd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut ids: Vec<(String, i32)> = rd
            .filter_map(Result::ok)
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                let id = name.strip_suffix(".json")?.parse::<i32>().ok()?;
                Some((name, id))
            })
            .filter(|&(_, id)| id > 0)
            .collect();
        ids.sort(); // Go's Glob sorts by name
        let mut out = Vec::new();
        for (_, id) in ids {
            if !alive(id) {
                self.remove(id);
                continue;
            }
            // a v0.1 pod writes "pid", not "id": not ours to show
            if let Ok(p) = self.load(id) {
                if p.id == id {
                    out.push(p);
                }
            }
        }
        Ok(out)
    }

    pub(crate) fn pause_file(&self) -> PathBuf {
        self.state.join("paused")
    }

    pub(crate) fn pause(&self, until: Option<SystemTime>) -> io::Result<()> {
        make_dir(&self.state)?;
        let body = match until {
            Some(t) => {
                let secs = t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
                format!("{secs}\n")
            }
            None => String::new(),
        };
        fs::write(self.pause_file(), body)
    }

    pub(crate) fn resume(&self) -> io::Result<()> {
        match fs::remove_file(self.pause_file()) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    pub(crate) fn pause_state(&self, now: SystemTime) -> PauseState {
        let Ok(raw) = fs::read_to_string(self.pause_file()) else {
            return PauseState::Active;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return PauseState::PausedIndefinitely;
        }
        let Ok(secs) = trimmed.parse::<u64>() else {
            return PauseState::PausedIndefinitely;
        };
        let until = UNIX_EPOCH + Duration::from_secs(secs);
        if now >= until {
            let _ = fs::remove_file(self.pause_file());
            return PauseState::Active;
        }
        PauseState::PausedUntil(until)
    }
}

/// `<id>.<n>.tmp`, created exclusively with mode 0600; the name never matches `*.json`.
fn create_temp(dir: &Path, id: i32) -> io::Result<(PathBuf, fs::File)> {
    static N: AtomicU32 = AtomicU32::new(0);
    let mut last = io::Error::other("no temp name");
    for _ in 0..100 {
        let name = format!(
            "{id}.{}-{}.tmp",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        );
        let path = dir.join(name);
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        opts.mode(0o600);
        match opts.open(&path) {
            Ok(f) => return Ok((path, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => last = e,
            Err(e) => return Err(e),
        }
    }
    Err(last)
}

/// Whether `pid` is a live process (see [`sys::process_alive`]).
fn alive(pid: i32) -> bool {
    sys::process_alive(pid)
}

pub(crate) fn save(p: &Pod) -> io::Result<()> {
    Store::from_env().save(p)
}

#[cfg(test)]
pub(crate) fn load(id: i32) -> io::Result<Pod> {
    Store::from_env().load(id)
}

pub(crate) fn remove(id: i32) {
    Store::from_env().remove(id);
}

pub(crate) fn list() -> io::Result<Vec<Pod>> {
    Store::from_env().list()
}

/// Listens on the pod's socket; requests are handled one at a time.
pub(crate) fn serve(
    id: i32,
    handler: impl Fn(Request) -> Reply + Send + 'static,
) -> io::Result<Server> {
    Store::from_env().serve(id, handler)
}

pub(crate) fn call(id: i32, req: &Request, timeout: Duration) -> io::Result<Reply> {
    Store::from_env().call(id, req, timeout)
}

pub(crate) fn pause(until: Option<SystemTime>) -> io::Result<()> {
    Store::from_env().pause(until)
}

pub(crate) fn resume() -> io::Result<()> {
    Store::from_env().resume()
}

pub(crate) fn pause_state() -> PauseState {
    Store::from_env().pause_state(SystemTime::now())
}

pub(crate) fn is_paused() -> bool {
    pause_state().is_paused()
}
