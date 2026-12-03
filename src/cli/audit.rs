//! `cryopod audit [--json]`: read-only. Lists the AI coding agents running now, their memory,
//! and which ones run outside cryopod. It never signals or touches a process.

use std::fmt::Write as _;
use std::io;

use serde::Serialize;

use super::out;
use crate::adopt::{under_pod, Adopter};
use crate::agents;
use crate::procs::{self, Table};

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
    let adopter = Adopter::real();
    let rows = scan(&t, &under_pod, &|pid| adopter.cwd_of(pid));
    if !as_json {
        out(&render(&rows));
        return 0;
    }
    let (total_mb, outside_count, outside_mb) = totals(&rows);
    let report = Report {
        agents: &rows,
        total_mb,
        outside_count,
        outside_mb,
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

/// One row per agent process with no agent above it (a pod is named like its agent, so the
/// agent under a pod folds into the pod's row), biggest first.
fn scan(
    t: &Table,
    under_pod: &dyn Fn(&Table, i32) -> io::Result<bool>,
    folder: &dyn Fn(i32) -> String,
) -> Vec<Row> {
    let names = agents::names();
    let is_agent = |pid| t.get(pid).is_some_and(|p| names.contains(&p.comm.as_str()));
    let mut rows: Vec<Row> = t
        .pids()
        .filter(|&pid| {
            is_agent(pid)
                && !t
                    .ancestors(pid)
                    .into_iter()
                    .any(|a| a != pid && is_agent(a))
        })
        .map(|pid| Row {
            pid,
            agent: t.get(pid).map(|p| p.comm.clone()).unwrap_or_default(),
            mb: t.tree_mb(pid),
            // An unknown answer counts as outside: audit only reports, it never acts on this.
            under_cryopod: under_pod(t, pid).unwrap_or(false),
            folder: folder(pid),
        })
        .collect();
    rows.sort_by(|a, b| b.mb.cmp(&a.mb).then(a.pid.cmp(&b.pid)));
    rows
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

fn render(rows: &[Row]) -> String {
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
        "\n{} {agents} {uses} about {}; {n_out} {is} not under cryopod ({}).",
        rows.len(),
        size(total),
        size(mb_out)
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
            scan(&t, &under_pod, &folder),
            [
                row(100, "claude", 584, false, "/w/app"),
                row(200, "claude", 463, true, ""),
                row(300, "codex", 150, false, ""),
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
            render(&rows),
            "    PID  AGENT          MEMORY  CRYOPOD  FOLDER\n\
             \x20   100  cursor-agent  1741 MB  no       /w/app\n\
             2000000  claude         717 MB  yes      \n\
             \n\
             2 agents use about 2.4 GB; 1 is not under cryopod (1.7 GB).\n\
             To start: run `cryopod setup`, then open new terminal tabs; agents started there freeze when idle.\n",
            "full table"
        );
        assert_eq!(
            render(&[]),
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
}
