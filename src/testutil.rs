//! Helpers for unit tests that need a scratch directory or a child that is always reaped.

use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::{Child, Command};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

#[cfg(unix)]
use nix::sys::signal::{killpg, Signal};
#[cfg(unix)]
use nix::unistd::Pid;

/// A fresh directory under the system temp dir, removed on drop.
#[derive(Debug)]
pub(crate) struct TempDir(PathBuf);

impl TempDir {
    pub(crate) fn new() -> TempDir {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "cryopod-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        TempDir(dir)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A child in its own process group; dropping it kills the whole group and reaps the child,
/// so `sh -c "sleep 30; :"` leaves no orphan `sleep`.
/// Unix only: its callers are Unix-only tests.
#[cfg(unix)]
#[derive(Debug)]
pub(crate) struct Group(Child);

#[cfg(unix)]
impl Group {
    pub(crate) fn start(cmd: &mut Command) -> Group {
        Group(cmd.process_group(0).spawn().expect("spawn child"))
    }

    pub(crate) fn pid(&self) -> i32 {
        i32::try_from(self.0.id()).expect("pid fits i32")
    }
}

#[cfg(unix)]
impl Drop for Group {
    fn drop(&mut self) {
        let _ = killpg(Pid::from_raw(self.pid()), Signal::SIGKILL);
        let _ = self.0.wait();
    }
}

static ENV_LOCK: Mutex<()> = Mutex::new(());

/// Any test that reads or writes process environment variables (`set_var`, `remove_var`, or
/// code such as `config::load` and `state::state_dir` that reads them) must hold this guard
/// for its whole body, so tests running on parallel threads do not see each other's changes.
pub(crate) fn env_lock() -> MutexGuard<'static, ()> {
    ENV_LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Creates an executable `dst` as a copy of `src`, made by a `cp` child process.
///
/// On Linux, exec fails with ETXTBSY ("Text file busy") while any process holds the file open
/// for writing. A file written by this test process can be held by a child that another test
/// thread forks at that moment, until that child execs. Only the short-lived `cp` ever opens
/// `dst` for writing here, so no fork of this process can hold it.
#[cfg(unix)]
pub(crate) fn copy_exe(src: &Path, dst: &Path) {
    let ok = Command::new("cp")
        .arg(src)
        .arg(dst)
        .status()
        .expect("run cp")
        .success();
    assert!(ok, "cp {} {} failed", src.display(), dst.display());
    fs::set_permissions(dst, fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// Creates an executable script `dst` with `body` (see [`copy_exe`] for why it is copied).
/// Unix only: its scripts are `sh` scripts, which Windows cannot run.
#[cfg(unix)]
pub(crate) fn write_exe(dst: &Path, body: &str) {
    let src = dst.with_extension("script-src");
    fs::write(&src, body).expect("write script source");
    copy_exe(&src, dst);
    fs::remove_file(&src).expect("remove script source");
}
