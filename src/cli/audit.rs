//! `cryopod audit [--json]`: read-only. Lists the AI coding agents running now, their memory,
//! and which ones run outside cryopod. It never signals or touches a process.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::io;

use serde::Serialize;

use super::out;
#[cfg(unix)]
use crate::adopt::{under_pod, Adopter};
use crate::agents;
use crate::procs::{self, Table};
use crate::state;

/// One agent process tree: the topmost agent process, with its helpers and subagents inside.
#[derive(Debug, PartialEq, Eq, Serialize)]
struct Row {
    pid: i32,
    agent: String,
    mb: u64,
    under_cryopod: bool,
    folder: String,
}

#[derive(Debug, Serialize)]
struct Report<'a> {
    agents: &'a [Row],
    total_mb: u64,
    outside_count: usize,
    outside_mb: u64,
    frozen_pods: usize,
}

/// An agent-named helper with no chat: Claude's Chrome bridge (`claude --chrome-native-host`)
/// or codex's background server (`codex app-server ...`). Whole words, so a prompt that only
/// mentions them still counts.
fn is_helper(p: &procs::Proc) -> bool {
    let mut words = p.args.split_whitespace().skip(1);
    let first = words.next();
    first == Some("app-server")
        || first == Some("--chrome-native-host")
        || words.any(|w| w == "--chrome-native-host")
}

const START: &str = "To start: run `cryopod setup`, then open new terminal tabs; agents started there freeze when idle.\n";

pub(super) fn audit(args: &[String]) -> i32 {
    let as_json = match args {
        [] => false,
        [a] if a == "--json" => true,
        _ => {
            eprintln!("usage: cryopod audit [--json]");
            return 2;
        }
    };
    let t = match procs::snapshot() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("cryopod: {e}");
            return 1;
        }
    };
    // a frozen pod is only the pod process, named like its agent: not an agent
    let frozen: HashSet<i32> = state::list()
        .unwrap_or_default()
        .iter()
        .filter(|p| p.state == "frozen")
        .map(|p| p.id)
        .collect();
    #[cfg(unix)]
    let rows = {
        let adopter = Adopter::real();
        scan(&t, &frozen, &under_pod, &|pid| adopter.cwd_of(pid))
    };
    // Windows: no lsof, so no folders; the pod check reads the executable paths instead.
    #[cfg(windows)]
    let rows = scan(&t, &frozen, &under_pod_windows, &|_| String::new());
    let frozen_pods = frozen.iter().filter(|&&id| t.get(id).is_some()).count();
    if !as_json {
        let text = render(&rows, frozen_pods);
        #[cfg(target_os = "macos")]
        let text = format!("{text}{}", spotlight_note(&rows));
        out(&text);
        return 0;
    }
    let (total_mb, outside_count, outside_mb) = totals(&rows);
    let report = Report {
        agents: &rows,
        total_mb,
        outside_count,
        outside_mb,
        frozen_pods,
    };
    match serde_json::to_string_pretty(&report) {
        Ok(s) => out(&format!("{s}\n")),
        Err(e) => {
            eprintln!("cryopod: {e}");
            return 1;
        }
    }
    0
}

/// Windows: whether `pid` or an ancestor runs the cryopod executable (a pod). Only the Unix
/// check needs an owner test; on Windows an unreadable executable simply does not count.
#[cfg(windows)]
#[expect(
    clippy::unnecessary_wraps,
    reason = "scan takes a fallible check; the Unix check can fail"
)]
fn under_pod_windows(t: &Table, pid: i32) -> io::Result<bool> {
    Ok(t.ancestors(pid).into_iter().any(|p| {
        procs::exec_path(p)
            .is_ok_and(|path| path.file_name() == Some(std::ffi::OsStr::new("cryopod.exe")))
    }))
}

/// One row per agent process with no agent above it (a pod is named like its agent, so the
/// agent under a pod folds into the pod's row), biggest first. Frozen pods (`frozen`) and
/// helpers named like an agent ([`is_helper`]) hold no chat and get no row.
fn scan(
    t: &Table,
    frozen: &HashSet<i32>,
    under_pod: &dyn Fn(&Table, i32) -> io::Result<bool>,
    folder: &dyn Fn(i32) -> String,
) -> Vec<Row> {
    let agent = |pid| t.get(pid).and_then(agent_of);
    let is_agent = |pid| agent(pid).is_some();
    let bridge = |pid| t.get(pid).is_some_and(is_helper);
    let mut rows: Vec<Row> = t
        .pids()
        .filter(|&pid| {
            is_agent(pid)
                && !frozen.contains(&pid)
                && !bridge(pid)
                && !t
                    .ancestors(pid)
                    .into_iter()
                    .any(|a| a != pid && is_agent(a))
        })
        .map(|pid| Row {
            pid,
            agent: agent(pid).unwrap_or_default().to_owned(),
            mb: t.tree_mb(pid),
            // An unknown answer counts as outside: audit only reports, it never acts on this.
            under_cryopod: under_pod(t, pid).unwrap_or(false),
            folder: folder(pid),
        })
        .collect();
    rows.sort_by(|a, b| b.mb.cmp(&a.mb).then(a.pid.cmp(&b.pid)));
    rows
}

/// The agent `p` runs: its own name, or the script a JS runtime runs (gemini, qwen and other
/// agents run as `node <path>/gemini`).
fn agent_of(p: &procs::Proc) -> Option<&'static str> {
    let names = agents::names();
    let by_name = |n: &str| names.iter().copied().find(|a| *a == n);
    if let Some(a) = by_name(&p.comm) {
        return Some(a);
    }
    let runtime = std::path::Path::new(&p.comm)
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| matches!(n, "node" | "bun"));
    if !runtime {
        return None;
    }
    // the first word after the runtime's own flags (`node --no-warnings <script>`)
    let script = p
        .args
        .split_whitespace()
        .skip(1)
        .find(|w| !w.starts_with('-'))?;
    by_name(std::path::Path::new(script).file_name()?.to_str()?)
}

/// Total MB, then the count and MB of rows outside cryopod.
fn totals(rows: &[Row]) -> (u64, usize, u64) {
    let outside = rows.iter().filter(|r| !r.under_cryopod);
    (
        rows.iter().map(|r| r.mb).sum(),
        outside.clone().count(),
        outside.map(|r| r.mb).sum(),
    )
}

fn render(rows: &[Row], frozen_pods: usize) -> String {
    if rows.is_empty() {
        return format!("No AI coding agents are running.\n{START}");
    }
    let mut s = format!(
        "{:>7}  {:<12}  {:>7}  {:<7}  {}\n",
        "PID", "AGENT", "MEMORY", "CRYOPOD", "FOLDER"
    );
    for r in rows {
        let pod = if r.under_cryopod { "yes" } else { "no" };
        let mb = format!("{:>4} MB", r.mb);
        let _ = writeln!(
            s,
            "{:>7}  {:<12}  {mb:>7}  {pod:<7}  {}",
            r.pid, r.agent, r.folder
        );
    }
    let (total, n_out, mb_out) = totals(rows);
    let (agents, uses) = if rows.len() == 1 {
        ("agent", "uses")
    } else {
        ("agents", "use")
    };
    let is = if n_out == 1 { "is" } else { "are" };
    let _ = writeln!(
        s,
        "\n{} {agents} {uses} about {}; {n_out} {is} not under cryopod ({}).{}",
        rows.len(),
        size(total),
        size(mb_out),
        match frozen_pods {
            0 => String::new(),
            1 => " 1 frozen pod holds none.".to_owned(),
            n => format!(" {n} frozen pods hold none."),
        }
    );
    s.push_str(START);
    s
}

/// MB under 1 GB, else GB to one decimal (rounded half up).
fn size(mb: u64) -> String {
    if mb < 1024 {
        return format!("{mb} MB");
    }
    let tenths = (mb * 10 + 512) / 1024;
    format!("{}.{} GB", tenths / 10, tenths % 10)
}

/// macOS: the processes that make up Spotlight's indexing, matched by executable basename.
#[cfg(target_os = "macos")]
const SPOTLIGHT: [&str; 5] = [
    "mds",
    "mds_stores",
    "mdworker",
    "mdworker_shared",
    "corespotlightd",
];

/// macOS: total %CPU of the Spotlight processes in `ps -Ao pcpu=,comm=` output. Each line is a
/// CPU figure, then the executable path (which may hold spaces). Bad lines are skipped.
#[cfg(target_os = "macos")]
fn spotlight_cpu(ps_output: &str) -> f64 {
    ps_output
        .lines()
        .filter_map(|line| line.trim().split_once(char::is_whitespace))
        .filter(|(_, comm)| {
            std::path::Path::new(comm.trim())
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| SPOTLIGHT.contains(&n))
        })
        .filter_map(|(cpu, _)| cpu.parse::<f64>().ok())
        .filter(|cpu| cpu.is_finite())
        .sum()
}

/// macOS: runs `ps` once. `None` if `ps` cannot start or exits with an error, so no hint shows.
#[cfg(target_os = "macos")]
fn spotlight_cpu_now() -> Option<f64> {
    let ran = std::process::Command::new("ps")
        .args(["-Ao", "pcpu=,comm="])
        .output()
        .ok()?;
    ran.status
        .success()
        .then(|| spotlight_cpu(&String::from_utf8_lossy(&ran.stdout)))
}

/// macOS: the longest common parent of `folders`, shown with `home` as `~`. `None` when there
/// are no folders, when the shared part is `/` or `home` itself, or when nothing is shared. One
/// folder gives itself.
#[cfg(target_os = "macos")]
fn common_folder(folders: &[&str], home: &str) -> Option<String> {
    let mut parts = folders
        .iter()
        .map(|f| std::path::Path::new(f).components().collect::<Vec<_>>());
    let first = parts.next()?;
    let shared = parts.fold(first, |acc, p| {
        let n = acc.iter().zip(&p).take_while(|(a, b)| a == b).count();
        acc.into_iter().take(n).collect()
    });
    let common: std::path::PathBuf = shared.into_iter().collect();
    let home = std::path::Path::new(home);
    if common.as_os_str().is_empty()
        || common.as_path() == std::path::Path::new("/")
        || common.as_path() == home
    {
        return None;
    }
    match common.strip_prefix(home) {
        Ok(rest) if !home.as_os_str().is_empty() => Some(format!("~/{}", rest.display())),
        _ => Some(common.display().to_string()),
    }
}

/// macOS: the hint sentence when Spotlight uses at least 50% CPU, else `None`. `folder` is the
/// display form from [`common_folder`]; `None` there reads as `your code folder`.
#[cfg(target_os = "macos")]
fn spotlight_hint(cpu: f64, folder: Option<String>) -> Option<String> {
    if cpu < 50.0 {
        return None;
    }
    let folder = folder.unwrap_or_else(|| "your code folder".to_owned());
    Some(format!(
        "Spotlight is using {cpu:.0}% CPU right now. If your agents write many files, stop it indexing them: System Settings > Spotlight > Search Privacy, then add {folder}."
    ))
}

/// macOS: the hint as a full line for the human output, or "" when it does not apply. Runs `ps`
/// only when there is at least one agent row.
#[cfg(target_os = "macos")]
fn spotlight_note(rows: &[Row]) -> String {
    if rows.is_empty() {
        return String::new();
    }
    let folders: Vec<&str> = rows
        .iter()
        .map(|r| r.folder.as_str())
        .filter(|f| !f.is_empty())
        .collect();
    let home = std::env::var("HOME").unwrap_or_default();
    spotlight_cpu_now()
        .and_then(|cpu| spotlight_hint(cpu, common_folder(&folders, &home)))
        .map_or_else(String::new, |hint| format!("{hint}\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procs::Proc;
    use std::time::Duration;

    fn p(pid: i32, parent: i32, comm: &str, mb: u64) -> Proc {
        Proc {
            pid,
            ppid: parent,
            uid: 501,
            rss_kb: mb * 1024,
            elapsed: Duration::ZERO,
            comm: comm.into(),
            args: comm.into(),
        }
    }

    /// Helpers and subagents count inside their agent's tree; a nested agent (a subagent, or
    /// the real agent under its pod, both named like an agent) gets no row of its own.
    #[test]
    fn one_row_per_top_agent_tree() {
        let t = Table::from_procs([
            p(1, 0, "launchd", 10),
            p(10, 1, "zsh", 5),
            p(100, 10, "claude", 300),
            p(101, 100, "node", 80), // an MCP server
            p(102, 100, "bash", 4),
            p(103, 102, "claude", 200), // a subagent run from a shell
            p(20, 1, "zsh", 5),
            p(200, 20, "claude", 3), // a pod: cryopod re-executed as "claude"
            p(201, 200, "claude", 400),
            p(202, 201, "node", 60),
            p(300, 1, "codex", 150),
            p(400, 1, "node", 999), // not an agent
            p(500, 1, "claude", 2), // a frozen pod: only the pod is left
            Proc {
                args: "claude --chrome-native-host".into(), // Claude's Chrome bridge, no chat
                ..p(600, 1, "claude", 30)
            },
            Proc {
                args: "codex app-server daemon pid-update-loop".into(), // codex's daemon
                ..p(700, 1, "codex", 20)
            },
            Proc {
                args: "node /opt/homebrew/bin/gemini -m flash".into(), // gemini runs on node
                ..p(800, 1, "node", 250)
            },
            Proc {
                args: "node /srv/app/server.js".into(),
                ..p(900, 1, "node", 50)
            },
            Proc {
                args: "codex fix the app-server crash".into(), // a prompt, not the daemon
                ..p(1000, 1, "codex", 120)
            },
            Proc {
                args: "node --no-warnings /x/bin/qwen".into(), // runtime flags first
                ..p(1100, 1, "node", 90)
            },
        ]);
        let under_pod = |_: &Table, pid: i32| match pid {
            200 => Ok(true),
            300 => Err(io::Error::other("unreadable")),
            _ => Ok(false),
        };
        let folder = |pid: i32| {
            if pid == 100 {
                "/w/app".into()
            } else {
                String::new()
            }
        };
        let row = |pid, agent: &str, mb, under_cryopod, folder: &str| Row {
            pid,
            agent: agent.into(),
            mb,
            under_cryopod,
            folder: folder.into(),
        };
        assert_eq!(
            scan(&t, &HashSet::from([500]), &under_pod, &folder),
            [
                row(100, "claude", 584, false, "/w/app"),
                row(200, "claude", 463, true, ""),
                row(800, "gemini", 250, false, ""),
                row(300, "codex", 150, false, ""),
                row(1000, "codex", 120, false, ""),
                row(1100, "qwen", 90, false, ""),
            ],
            "rows sorted by memory, nested agents folded in, unknown pod state counted as outside"
        );
    }

    #[test]
    fn render_lists_rows_then_summary_then_how_to_start() {
        let rows = [
            Row {
                pid: 100,
                agent: "cursor-agent".into(),
                mb: 1741,
                under_cryopod: false,
                folder: "/w/app".into(),
            },
            Row {
                pid: 2_000_000,
                agent: "claude".into(),
                mb: 717,
                under_cryopod: true,
                folder: String::new(),
            },
        ];
        assert_eq!(
            render(&rows, 3),
            "    PID  AGENT          MEMORY  CRYOPOD  FOLDER\n\
             \x20   100  cursor-agent  1741 MB  no       /w/app\n\
             2000000  claude         717 MB  yes      \n\
             \n\
             2 agents use about 2.4 GB; 1 is not under cryopod (1.7 GB). 3 frozen pods hold none.\n\
             To start: run `cryopod setup`, then open new terminal tabs; agents started there freeze when idle.\n",
            "full table"
        );
        assert_eq!(
            render(&[], 0),
            "No AI coding agents are running.\n\
             To start: run `cryopod setup`, then open new terminal tabs; agents started there freeze when idle.\n",
            "empty table"
        );
    }

    #[test]
    fn size_switches_to_gb_with_one_decimal() {
        assert_eq!(size(0), "0 MB", "zero");
        assert_eq!(size(1023), "1023 MB", "under a GB");
        assert_eq!(size(1024), "1.0 GB", "one GB");
        assert_eq!(size(2458), "2.4 GB", "rounds to tenths");
        assert_eq!(size(2509), "2.5 GB", "rounds half up");
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn spotlight_cpu_sums_only_spotlight_processes() {
        let ps = [
            "  12.5 /System/Library/Frameworks/Metadata.framework/Support/mds_stores",
            "   4.0 /usr/libexec/mdworker_shared",
            "   9.0 /usr/bin/mdsx",
            "   1.0 /usr/bin/mds_helper",
            "   2.0 /Applications/My App/corespotlightd",
            "   0.5 mds",
            "   NaN /usr/libexec/mdworker",
            "   bad /usr/libexec/mdworker",
            "   3.0",
            "",
        ]
        .join("\n");
        assert_eq!(
            spotlight_cpu(&ps),
            19.0,
            "only the five Spotlight names count; bad and NaN lines are skipped"
        );
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn common_folder_is_the_longest_shared_parent() {
        let home = "/Users/me";
        let shared = |folders: &[&str], home| common_folder(folders, home);
        assert_eq!(
            shared(&["/Users/me/Code/a", "/Users/me/Code/b"], home).as_deref(),
            Some("~/Code"),
            "siblings share their parent"
        );
        assert_eq!(
            shared(&["/Users/me/Code/a", "/Users/me/Code/ab"], home).as_deref(),
            Some("~/Code"),
            "a name that starts the same is not a shared folder"
        );
        assert_eq!(
            shared(&["/Users/me/Code/a"], home).as_deref(),
            Some("~/Code/a"),
            "one folder gives that folder"
        );
        assert_eq!(
            shared(&["/Users/me/a", "/Users/me/b"], home).as_deref(),
            None,
            "only HOME shared gives no folder"
        );
        assert_eq!(shared(&[], home).as_deref(), None, "no folders");
        assert_eq!(
            shared(&["/a", "/b"], home).as_deref(),
            None,
            "only / shared"
        );
        assert_eq!(
            shared(&["/Volumes/x/a", "/Volumes/x/b"], home).as_deref(),
            Some("/Volumes/x"),
            "outside HOME keeps its full path"
        );
        assert_eq!(
            shared(&["/w/app"], "").as_deref(),
            Some("/w/app"),
            "an empty HOME is not replaced"
        );
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn hint_shows_from_fifty_percent_only() {
        assert!(
            spotlight_hint(49.9, Some("~/Code".into())).is_none(),
            "under 50: no hint"
        );
        assert_eq!(
            spotlight_hint(50.0, Some("~/Code".into())).as_deref(),
            Some("Spotlight is using 50% CPU right now. If your agents write many files, stop it indexing them: System Settings > Spotlight > Search Privacy, then add ~/Code."),
            "at 50 with a folder"
        );
        assert!(
            spotlight_hint(73.6, None).is_some_and(
                |h| h.contains("is using 74% CPU") && h.ends_with("add your code folder.")
            ),
            "rounds to a whole number; no common folder says your code folder"
        );
    }
}
