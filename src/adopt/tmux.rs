//! tmux panes: `list-panes`, `capture-pane` and `send-keys`.

use std::io;

use super::{Adopter, Pane};
use crate::agents;
use crate::procs::{self, Table};

impl Adopter {
    pub(super) fn tmux_panes(&self, t: &Table) -> io::Result<Vec<Pane>> {
        let out = self.output(
            "tmux",
            &[
                "list-panes",
                "-a",
                "-F",
                "#{pane_id} #{pane_pid} #{pane_current_path}",
            ],
        )?;
        if !out.status.success() {
            // no tmux server means no tmux panes
            if String::from_utf8_lossy(&out.stderr).contains("no server running") {
                return Ok(Vec::new());
            }
            return Err(io::Error::other(format!("tmux list-panes: {}", out.status)));
        }
        let names = agents::names();
        let is_agent = |p: i32| t.get(p).is_some_and(|r| names.contains(&r.comm.as_str()));
        let mut res = Vec::new();
        for line in String::from_utf8_lossy(&out.stdout).split('\n') {
            let mut f = line.splitn(3, ' ');
            let (Some(id), Some(root), Some(cwd)) = (f.next(), f.next(), f.next()) else {
                continue;
            };
            let Ok(root) = root.parse::<i32>() else {
                continue;
            };
            let kids = t.descendants(root);
            for &p in &kids {
                if !is_agent(p) {
                    continue;
                }
                // outermost only: a nested agent (or a pod's child) is not the pane's own agent
                if t.ancestors(p)
                    .iter()
                    .any(|&a| a != p && is_agent(a) && kids.contains(&a))
                {
                    continue;
                }
                let Ok(mut argv) = procs::argv(p) else {
                    continue;
                };
                let Some(comm) = t.get(p).map(|r| r.comm.clone()) else {
                    continue;
                };
                let Some(first) = argv.first_mut() else {
                    continue;
                };
                first.clone_from(&comm);
                res.push(Pane {
                    id: id.to_owned(),
                    pid: p,
                    name: comm,
                    argv,
                    cwd: cwd.to_owned(),
                });
            }
        }
        Ok(res)
    }

    pub(super) fn tmux_read(&self, id: &str) -> io::Result<Vec<u8>> {
        self.stdout_of("tmux", &["capture-pane", "-e", "-p", "-t", id])
    }

    pub(super) fn tmux_type(&self, id: &str, cmd: &str) -> io::Result<()> {
        self.stdout_of("tmux", &["send-keys", "-t", id, "-l", cmd])?;
        self.stdout_of("tmux", &["send-keys", "-t", id, "Enter"])
            .map(drop)
    }
}
