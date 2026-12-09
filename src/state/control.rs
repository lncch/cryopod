//! The control socket: one JSON line each way, connections handled one at a time.

use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(windows)]
use uds_windows::{UnixListener, UnixStream};

use serde::{Deserialize, Serialize};

use super::{Pod, Store};

/// A request from `list`, `freeze`, `thaw` or another pod.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Request {
    /// freeze | check | thaw | status | pin | unpin | close
    pub(crate) op: String,
    pub(crate) force: bool,
    pub(crate) caller: i32,
    /// Freeze or check only if unused this long.
    pub(crate) min_idle_seconds: f64,
}

/// The answer. `pod` is always present, as in v0.2.1.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Reply {
    pub(crate) ok: bool,
    pub(crate) error: String,
    pub(crate) pod: Pod,
}

/// Requests over 64 KB are refused.
const MAX_REQUEST: u64 = 64 << 10;
const WRITE_DEADLINE: Duration = Duration::from_secs(10);

/// Makes `dir` and checks it is ours, a real directory (not a symlink) and private.
#[cfg(windows)]
pub(super) fn ensure_dir(dir: &Path) -> io::Result<()> {
    // The state dir is in the user's profile: its owner and mode are not checked.
    fs::create_dir_all(dir)
}

/// Makes `dir` and checks it is ours, a real directory (not a symlink) and private.
#[cfg(unix)]
pub(super) fn ensure_dir(dir: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let md = fs::symlink_metadata(dir)?;
    if !md.is_dir() || md.uid() != nix::unistd::getuid().as_raw() {
        return Err(io::Error::other(format!(
            "{}: not a directory owned by this user",
            dir.display()
        )));
    }
    if md.permissions().mode() & 0o077 != 0 {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// A running control socket. Dropping it (or [`Server::stop`]) closes the socket, removes the
/// file and waits up to [`STOP_WAIT`] for a request already being handled: the pod may exit
/// right after (`cryopod close`), and its answer must go out first.
#[derive(Debug)]
pub(crate) struct Server {
    path: std::path::PathBuf,
    stopped: Arc<AtomicBool>,
    done: mpsc::Receiver<()>,
}

/// How long stopping waits for an answer still being written.
const STOP_WAIT: Duration = Duration::from_secs(2);

impl Server {
    pub(crate) fn stop(self) {
        drop(self);
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        // wake the blocked accept so the loop sees the flag and ends
        let _ = UnixStream::connect(&self.path);
        let _ = fs::remove_file(&self.path);
        let _ = self.done.recv_timeout(STOP_WAIT);
    }
}

impl Store {
    pub(crate) fn serve(
        &self,
        id: i32,
        handler: impl Fn(Request) -> Reply + Send + 'static,
    ) -> io::Result<Server> {
        let path = self.socket_for(id);
        ensure_dir(path.parent().unwrap_or(Path::new(".")))?;
        let _ = fs::remove_file(&path);
        let ln = UnixListener::bind(&path)?;
        #[cfg(unix)]
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        let stopped = Arc::new(AtomicBool::new(false));
        let (flag, deadline) = (Arc::clone(&stopped), self.read_deadline);
        let (done_tx, done) = mpsc::channel();
        thread::spawn(move || {
            run_loop(|| ln.accept().map(|(c, _)| c), &flag, deadline, &handler);
            let _ = done_tx.send(());
        });
        Ok(Server {
            path,
            stopped,
            done,
        })
    }

    pub(crate) fn call(&self, id: i32, req: &Request, timeout: Duration) -> io::Result<Reply> {
        let path = self.socket_for(id);
        // std has no connect timeout; a full backlog would block, so connect on a helper thread
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || drop(tx.send(UnixStream::connect(path))));
        let mut c = rx
            .recv_timeout(timeout)
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "connect timed out"))??;
        let t = Some(timeout.max(Duration::from_millis(1)));
        c.set_read_timeout(t)?;
        c.set_write_timeout(t)?;
        let mut b = serde_json::to_vec(req).map_err(io::Error::other)?;
        b.push(b'\n');
        c.write_all(&b)?;
        let mut line = Vec::new();
        BufReader::new(&c).read_until(b'\n', &mut line)?;
        if line.last() != Some(&b'\n') {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(serde_json::from_slice(&line)?)
    }
}

/// Accepts until `stopped`. A failed accept is transient: pause 50 ms and go on.
pub(super) fn run_loop(
    mut accept: impl FnMut() -> io::Result<UnixStream>,
    stopped: &AtomicBool,
    read_deadline: Duration,
    handle: &dyn Fn(Request) -> Reply,
) {
    while !stopped.load(Ordering::SeqCst) {
        match accept() {
            Ok(c) if !stopped.load(Ordering::SeqCst) => serve_conn(&c, read_deadline, handle),
            Ok(_) => {}
            Err(_) => thread::sleep(Duration::from_millis(50)),
        }
    }
}

fn serve_conn(c: &UnixStream, read_deadline: Duration, handle: &dyn Fn(Request) -> Reply) {
    let deadline = Deadline {
        c,
        until: Instant::now() + read_deadline,
    };
    let rep = read_request(deadline).map_or_else(
        |_| Reply {
            error: "bad request".into(),
            ..Reply::default()
        },
        handle,
    );
    // a fresh deadline: the handler may have run longer than the read allowed
    let _ = c.set_write_timeout(Some(WRITE_DEADLINE));
    if let Ok(mut b) = serde_json::to_vec(&rep) {
        b.push(b'\n');
        let _ = { c }.write_all(&b);
    }
}

/// Reads from the connection until one absolute deadline, as Go's `SetReadDeadline` did: each
/// read gets only the time left, so a client dripping bytes cannot hold the loop.
struct Deadline<'a> {
    c: &'a UnixStream,
    until: Instant,
}

impl Read for Deadline<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.c.set_read_timeout(Some(left))?;
        self.c.read(buf)
    }
}

fn read_request(c: Deadline<'_>) -> io::Result<Request> {
    let mut line = Vec::new();
    BufReader::new(c.take(MAX_REQUEST)).read_until(b'\n', &mut line)?;
    if line.last() != Some(&b'\n') {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(serde_json::from_slice(&line)?)
}
