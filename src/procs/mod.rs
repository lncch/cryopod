//! The process table and the exact argv of running processes.

mod argv;

use std::collections::{HashMap, HashSet};
#[cfg(windows)]
use std::io;
#[cfg(unix)]
use std::io::{self, BufRead, BufReader};
use std::path::PathBuf;
#[cfg(unix)]
use std::process::{Command, Stdio};
use std::time::Duration;
#[cfg(unix)]
use std::time::SystemTime;

#[cfg(windows)]
use crate::sys;

/// One row of the process table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Proc {
    pub(crate) pid: i32,
    pub(crate) ppid: i32,
    pub(crate) uid: u32,
    pub(crate) rss_kb: u64,
    pub(crate) elapsed: Duration,
    pub(crate) comm: String,
    pub(crate) args: String,
}

/// Every process, by pid.
#[derive(Debug, Default)]
pub(crate) struct Table(HashMap<i32, Proc>);

/// `cmd` is left out: it launches the agent itself on Windows and lives as long.
const SHELLS: [&str; 7] = ["bash", "zsh", "sh", "fish", "dash", "powershell", "pwsh"];

/// Lists every process with one `ps` call.
pub(crate) fn snapshot() -> io::Result<Table> {
    snapshot_where(&|_| true)
}

/// Like [`snapshot`], but only shells and the agents in `names` keep their `comm` and `args`;
/// the other rows keep only their numbers. That is all the pod's checks read (tree, memory,
/// ancestors, busy shells, subagents), and it saves a string pair per process on every tick.
pub(crate) fn snapshot_for_pod(names: &[&str]) -> io::Result<Table> {
    snapshot_where(&|comm| SHELLS.contains(&comm) || names.contains(&comm))
}

/// Rows a machine usually has fewer of, so the table rarely grows while it fills.
const TABLE_CAPACITY: usize = 1024;

/// Reads the Toolhelp snapshot; only rows whose comm passes `keep` get their command line.
#[cfg(windows)]
fn snapshot_where(keep: &dyn Fn(&str) -> bool) -> io::Result<Table> {
    let mut rows = HashMap::with_capacity(TABLE_CAPACITY);
    for r in sys::process_rows()? {
        let kept = keep(&r.exe);
        let args = if kept {
            sys::command_line(r.pid).unwrap_or_default()
        } else {
            String::new()
        };
        let comm = if kept { r.exe } else { String::new() };
        let p = Proc {
            pid: r.pid,
            ppid: r.ppid,
            uid: 0,
            rss_kb: r.rss_kb,
            elapsed: r.elapsed,
            comm,
            args,
        };
        rows.insert(p.pid, p);
    }
    Ok(Table(rows))
}

/// Reads `ps` line by line from its pipe; only rows whose comm passes `keep` copy their text.
#[cfg(unix)]
fn snapshot_where(keep: &dyn Fn(&str) -> bool) -> io::Result<Table> {
    let mut child = Command::new("ps")
        .args(["-axo", "pid=,ppid=,uid=,rss=,etime=,args="])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut rows = HashMap::with_capacity(TABLE_CAPACITY);
    if let Some(out) = child.stdout.take() {
        let mut reader = BufReader::new(out);
        let mut line = Vec::new();
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(e);
                }
            }
            if let Some(p) = argv::parse_ps_line(&String::from_utf8_lossy(&line), keep) {
                rows.insert(p.pid, p);
            }
        }
    }
    let status = child.wait()?;
    if !status.success() {
        return Err(io::Error::other(format!("ps: {status}")));
    }
    Ok(Table(rows))
}

/// The exact argv of `pid`.
#[cfg_attr(
    windows,
    expect(dead_code, reason = "only adopt, which is Unix-only, asks")
)]
pub(crate) fn argv(pid: i32) -> io::Result<Vec<String>> {
    argv::read_argv(pid)
}

/// The file `pid` was started from. A process can change its argv[0] (a pod does), not this.
/// On Linux a ` (deleted)` suffix, added when the file was replaced on disk, is dropped.
pub(crate) fn exec_path(pid: i32) -> io::Result<PathBuf> {
    argv::read_exec_path(pid)
}

/// Windows: every process counts. The pod's agent is on its own pseudoconsole, and no cheap
/// test tells which processes are attached to it, so this answers "yes" for all of them.
#[cfg(windows)]
#[expect(
    dead_code,
    clippy::unnecessary_wraps,
    reason = "only adopt, which is Unix-only, asks; same signature as the Unix version"
)]
pub(crate) fn foreground(_pid: i32) -> io::Result<bool> {
    Ok(true)
}

/// Whether `pid` belongs to its terminal's foreground process group (`ps` pgid = tpgid).
/// A process with no terminal shows tpgid 0 or -1, so it is never the foreground.
#[cfg(unix)]
pub(crate) fn foreground(pid: i32) -> io::Result<bool> {
    let out = Command::new("ps")
        .args(["-o", "pgid=,tpgid=", "-p", &pid.to_string()])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut nums = text.split_whitespace().map(str::parse::<i64>);
    match (nums.next(), nums.next()) {
        (Some(Ok(group)), Some(Ok(front))) => Ok(front > 0 && group == front),
        _ => Err(io::Error::other(format!("ps: no process {pid}"))),
    }
}

/// Now minus the process's elapsed time; `None` if `pid` is unknown.
#[cfg(unix)]
pub(crate) fn start_time(table: &Table, pid: i32) -> Option<SystemTime> {
    SystemTime::now().checked_sub(table.get(pid)?.elapsed)
}

impl Table {
    pub(crate) fn get(&self, pid: i32) -> Option<&Proc> {
        self.0.get(&pid)
    }

    /// Every pid in the table, in no particular order.
    pub(crate) fn pids(&self) -> impl Iterator<Item = i32> + '_ {
        self.0.keys().copied()
    }

    /// A table of the given rows (tests build tables by hand).
    #[cfg(test)]
    pub(crate) fn from_procs(rows: impl IntoIterator<Item = Proc>) -> Table {
        Table(rows.into_iter().map(|p| (p.pid, p)).collect())
    }

    /// Renames a row (tests: macOS `ps` shows argv[0], Linux the file name).
    #[cfg(all(test, unix))]
    pub(crate) fn set_comm(&mut self, pid: i32, comm: &str) {
        if let Some(p) = self.0.get_mut(&pid) {
            comm.clone_into(&mut p.comm);
        }
    }

    pub(crate) fn descendants(&self, pid: i32) -> Vec<i32> {
        let mut kids: HashMap<i32, Vec<i32>> = HashMap::new();
        for p in self.0.values() {
            kids.entry(p.ppid).or_default().push(p.pid);
        }
        let mut out = Vec::new();
        let mut todo = vec![pid];
        // A cycle (pid 0 is its own parent on macOS) must end the walk, not repeat it.
        let mut seen = HashSet::from([pid]);
        while let Some(n) = todo.pop() {
            for &c in kids.get(&n).into_iter().flatten() {
                if seen.insert(c) {
                    out.push(c);
                    todo.push(c);
                }
            }
        }
        out
    }

    /// The resident memory of `pid` plus its descendants, in MB.
    pub(crate) fn tree_mb(&self, pid: i32) -> u64 {
        let kb: u64 = std::iter::once(pid)
            .chain(self.descendants(pid))
            .filter_map(|p| self.get(p))
            .map(|p| p.rss_kb)
            .sum();
        kb / 1024
    }

    pub(crate) fn ancestors(&self, mut pid: i32) -> HashSet<i32> {
        let mut seen = HashSet::new();
        while pid > 1 && seen.insert(pid) {
            pid = self.get(pid).map_or(0, |p| p.ppid);
        }
        seen
    }

    /// Shells under `pid` older than `min`; a background command may still run in one.
    pub(crate) fn busy_shells(&self, pid: i32, min: Duration) -> Vec<i32> {
        self.matching(pid, |p| {
            SHELLS.contains(&p.comm.as_str())
                && p.elapsed > min
                && !p.args.contains("statusline")
                && !p.args.contains("fsmonitor--daemon")
        })
    }

    /// The agent process for a pod child: the child itself, or, when the child is a launcher
    /// (Windows starts `cmd.exe /c claude.cmd`), its first direct child with an agent name.
    pub(crate) fn agent_root(&self, pid: i32, names: &[&str]) -> i32 {
        let is_agent = |p: &Proc| names.contains(&p.comm.as_str());
        if self.get(pid).is_some_and(is_agent) {
            return pid;
        }
        self.0
            .values()
            .filter(|p| p.ppid == pid && is_agent(p))
            .map(|p| p.pid)
            .min()
            .unwrap_or(pid)
    }

    /// Descendants of `pid` whose comm is an agent name (subagents).
    pub(crate) fn agent_children(&self, pid: i32, names: &[&str]) -> Vec<i32> {
        self.matching(pid, |p| names.contains(&p.comm.as_str()))
    }

    fn matching(&self, pid: i32, keep: impl Fn(&Proc) -> bool) -> Vec<i32> {
        let mut out = self.descendants(pid);
        out.retain(|&p| self.get(p).is_some_and(&keep));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_fsmonitor_daemon_wrapper_is_not_a_busy_shell() {
        let row = |pid, ppid, comm: &str, args: &str| Proc {
            pid,
            ppid,
            uid: 0,
            rss_kb: 0,
            elapsed: Duration::from_secs(600),
            comm: comm.to_owned(),
            args: args.to_owned(),
        };
        let wrapper = "/bin/sh -c exec 3<&0; \"$@\" & watcher=$!; (read -r _ <&3; kill 0) & stopper=$!; wait $watcher; kill $stopper sh /opt/homebrew/bin/git fsmonitor--daemon run";
        let t = Table(HashMap::from([
            (1, row(1, 0, "claude", "claude")),
            (2, row(2, 1, "sh", wrapper)),
            (3, row(3, 2, "sh", wrapper)),
            (4, row(4, 1, "sh", "/bin/sh -c npm run dev")),
        ]));
        assert_eq!(t.busy_shells(1, Duration::from_secs(5)), [4]);
    }

    #[test]
    fn a_powershell_command_counts_as_a_busy_shell() {
        let row = |pid, ppid, comm: &str| Proc {
            pid,
            ppid,
            uid: 0,
            rss_kb: 0,
            elapsed: Duration::from_secs(60),
            comm: comm.to_owned(),
            args: String::new(),
        };
        for comm in ["powershell", "pwsh"] {
            let t = Table(HashMap::from([
                (1, row(1, 0, "claude")),
                (2, row(2, 1, comm)),
            ]));
            assert_eq!(t.busy_shells(1, Duration::from_secs(5)), [2], "{comm}");
        }
    }
    #[cfg(unix)]
    use crate::testutil::{copy_exe, Group, TempDir};
    use std::collections::HashSet;
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    #[cfg(unix)]
    use std::process::Command;
    #[cfg(unix)]
    use std::thread::sleep;
    use std::time::Duration;

    fn me() -> i32 {
        i32::try_from(std::process::id()).unwrap()
    }

    #[cfg(unix)]
    fn parent() -> i32 {
        i32::try_from(std::os::unix::process::parent_id()).unwrap()
    }

    fn row(pid: i32, parent: i32) -> (i32, Proc) {
        let p = Proc {
            pid,
            ppid: parent,
            uid: 0,
            rss_kb: 1024,
            elapsed: Duration::ZERO,
            comm: String::new(),
            args: String::new(),
        };
        (pid, p)
    }

    #[test]
    fn descendants_survive_cycles() {
        // pid 0 is its own parent; 1 and 2 are each other's parent; 3 hangs off 2.
        let tb = Table([row(0, 0), row(1, 2), row(2, 1), row(3, 2)].into());
        assert_eq!(tb.descendants(0), Vec::<i32>::new());
        let mut d = tb.descendants(1);
        d.sort_unstable();
        assert_eq!(d, [2, 3]);
        assert_eq!(tb.tree_mb(1), 3);
        assert_eq!(tb.ancestors(3), HashSet::from([2, 3]));
    }

    #[test]
    #[cfg(unix)]
    fn snapshot_finds_self() {
        let tb = snapshot().unwrap();
        let p = tb.get(me()).expect("self missing");
        assert_eq!(p.ppid, parent());
    }

    /// A process that runs its terminal's foreground group is the foreground program; one in a
    /// group of its own (backgrounded, or with no terminal) is not.
    #[test]
    #[cfg(unix)]
    fn foreground_tells_the_terminal_owner_from_a_background_process() {
        let (_master, slave) = crate::sys::openpty(&crate::sys::Winsize {
            rows: 24,
            cols: 80,
            ..crate::sys::Winsize::default()
        })
        .unwrap();
        let mut owner = crate::sys::spawn_on_pty(Command::new("sleep").arg("30"), &slave).unwrap();
        let bg = Group::start(Command::new("sleep").arg("30"));
        sleep(Duration::from_millis(300));
        let pid = i32::try_from(owner.id()).unwrap();
        let fg = foreground(pid);
        let _ = owner.kill();
        let _ = owner.wait();
        assert!(fg.unwrap(), "the session leader on its own pty");
        assert!(
            !foreground(bg.pid()).unwrap(),
            "a process group with no terminal"
        );
    }

    /// The pod's table keeps every row's numbers (tree, memory, ancestors) but text only for
    /// shells and agents, and answers the pod's checks like the full table.
    #[test]
    #[cfg(unix)]
    fn snapshot_for_pod_keeps_numbers_and_only_shell_and_agent_text() {
        let c = Group::start(Command::new("sh").args(["-c", "sleep 30; :"]));
        sleep(Duration::from_millis(1200));
        let (full, slim) = (snapshot().unwrap(), snapshot_for_pod(&["claude"]).unwrap());
        let me_row = slim.get(me()).expect("self missing");
        assert_eq!(me_row.ppid, parent());
        assert!(
            me_row.comm.is_empty() && me_row.args.is_empty(),
            "{me_row:?}"
        );
        let sh = slim.get(c.pid()).expect("sh missing");
        assert_eq!(
            (sh.comm.as_str(), sh.args.as_str()),
            ("sh", "sh -c sleep 30; :")
        );
        assert!(slim.descendants(me()).contains(&c.pid()));
        assert_eq!(slim.ancestors(c.pid()), full.ancestors(c.pid()));
        assert!(slim.busy_shells(me(), Duration::ZERO).contains(&c.pid()));
    }

    // The trailing "; :" stops sh from exec-ing sleep, so sh stays the child.
    #[test]
    #[cfg(unix)]
    fn descendants_and_busy_shells() {
        let c = Group::start(Command::new("sh").args(["-c", "sleep 30; :"]));
        sleep(Duration::from_millis(1200)); // ps elapsed time has 1 s resolution
        let tb = snapshot().unwrap();
        assert!(
            tb.descendants(me()).contains(&c.pid()),
            "child not in descendants"
        );
        assert!(
            tb.busy_shells(me(), Duration::ZERO).contains(&c.pid()),
            "child not in busy_shells(0)"
        );
        assert_eq!(
            tb.busy_shells(me(), Duration::from_secs(3600)),
            Vec::<i32>::new()
        );
        assert!(tb.tree_mb(me()) > 0, "tree_mb should be positive");
        assert!(
            tb.ancestors(c.pid()).contains(&me()),
            "self should be an ancestor of child"
        );
    }

    #[test]
    #[cfg(unix)]
    fn argv_keeps_spaces() {
        let c = Group::start(Command::new("sh").args(["-c", "sleep 30; :", "two words", "third"]));
        sleep(Duration::from_millis(200));
        let want = ["sh", "-c", "sleep 30; :", "two words", "third"];
        assert_eq!(argv(c.pid()).unwrap(), want);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn argv_empty_argv0() {
        use std::os::unix::process::CommandExt;
        let c = Group::start(Command::new("/bin/sleep").arg0("").arg("30"));
        sleep(Duration::from_millis(200));
        assert_eq!(argv(c.pid()).unwrap(), ["", "30"]);
    }

    #[test]
    fn exec_path_of_self() {
        let want = fs::canonicalize(std::env::current_exe().unwrap()).unwrap();
        let got = exec_path(me()).unwrap();
        assert_eq!(fs::canonicalize(got).unwrap(), want);
    }

    /// The test that runs inside the copy named `claude`; not a real test.
    #[test]
    fn helper_sleep() {
        if std::env::var("CRYOPOD_HELPER_SLEEP").is_ok_and(|v| v == "1") {
            std::thread::sleep(Duration::from_secs(30));
            std::process::exit(0);
        }
    }

    #[test]
    fn agent_root_skips_a_launcher() {
        let row = |pid, ppid, comm: &str| Proc {
            pid,
            ppid,
            uid: 0,
            rss_kb: 0,
            elapsed: Duration::ZERO,
            comm: comm.into(),
            args: String::new(),
        };
        // Windows: pod child cmd (10) -> claude (11) -> subagent claude (12).
        let win = Table::from_procs([row(10, 1, ""), row(11, 10, "claude"), row(12, 11, "claude")]);
        assert_eq!(win.agent_root(10, &["claude"]), 11);
        assert_eq!(
            win.agent_children(win.agent_root(10, &["claude"]), &["claude"]),
            vec![12]
        );
        // Unix: the pod child is the agent; its claude child is a subagent.
        let unix = Table::from_procs([row(10, 1, "claude"), row(11, 10, "claude")]);
        assert_eq!(unix.agent_root(10, &["claude"]), 10);
        assert_eq!(unix.agent_children(10, &["claude"]), vec![11]);
        // A launcher with no agent under it stays the root.
        let none = Table::from_procs([row(10, 1, ""), row(11, 10, "ping")]);
        assert_eq!(none.agent_root(10, &["claude"]), 10);
    }

    #[test]
    #[cfg(unix)]
    fn agent_children() {
        // A process named "claude" that only sleeps. A symlink to /bin/sleep does not work
        // everywhere (multicall coreutils exit when called as "claude"); a copy of this test
        // binary runs anywhere.
        let dir = TempDir::new();
        let bin = dir.path().join("claude");
        copy_exe(&std::env::current_exe().unwrap(), &bin);
        let c = Group::start(
            Command::new(&bin)
                .args(["--exact", "procs::tests::helper_sleep", "--test-threads=1"])
                .env("CRYOPOD_HELPER_SLEEP", "1"),
        );
        sleep(Duration::from_millis(200));
        let tb = snapshot().unwrap();
        assert!(
            tb.agent_children(me(), &["claude"]).contains(&c.pid()),
            "claude child not found"
        );
        assert_eq!(tb.agent_children(me(), &["codex"]), Vec::<i32>::new());
    }

    #[test]
    #[cfg(unix)]
    fn snapshot_uid() {
        // A file we create is owned by our uid.
        let dir = TempDir::new();
        let uid = fs::metadata(dir.path()).unwrap().uid();
        assert_eq!(snapshot().unwrap().get(me()).unwrap().uid, uid);
    }

    #[test]
    #[cfg(unix)]
    fn start_time_is_now_minus_elapsed() {
        let tb = snapshot().unwrap();
        let t = start_time(&tb, me()).expect("self has a start time");
        assert!(t <= std::time::SystemTime::now());
        assert!(start_time(&tb, -1).is_none());
    }
}
