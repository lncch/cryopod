//! herdr panes: `herdr agent list`, `pane process-info`, `pane read` and `pane run`.

use std::io;

use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;

use super::{Adopter, Pane};
use crate::agents;

#[derive(Default, Deserialize)]
struct AgentList {
    agents: Option<Vec<ListedAgent>>,
}

#[derive(Deserialize)]
struct ListedAgent {
    pane_id: Option<String>,
    agent: Option<String>,
}

#[derive(Default, Deserialize)]
struct ProcessInfo {
    process_info: Option<Info>,
}

#[derive(Default, Deserialize)]
struct Info {
    foreground_processes: Option<Vec<Foreground>>,
}

#[derive(Deserialize)]
struct Foreground {
    pid: Option<i32>,
    argv0: Option<String>,
    argv: Option<Vec<String>>,
    cwd: Option<String>,
}

impl Adopter {
    /// Runs herdr and returns the `result` object of its `{"id":..,"result":{..}}` reply.
    fn herdr_json<T: DeserializeOwned + Default>(&self, args: &[&str]) -> io::Result<T> {
        let bad = |what: &dyn std::fmt::Display| {
            io::Error::other(format!("herdr {}: {what}", args.join(" ")))
        };
        let out = self.stdout_of("herdr", args)?;
        let reply: Value =
            serde_json::from_slice(&out).map_err(|e| bad(&format!("bad JSON: {e}")))?;
        match reply.get("result") {
            None => Err(bad(&"bad JSON: no result")),
            Some(Value::Null) => Ok(T::default()),
            Some(r) => T::deserialize(r).map_err(|e| bad(&format!("bad JSON: {e}"))),
        }
    }

    pub(super) fn herdr_panes(&self) -> io::Result<Vec<Pane>> {
        let list: AgentList = self.herdr_json(&["agent", "list"])?;
        let mut out = Vec::new();
        for a in list.agents.unwrap_or_default() {
            let (id, name) = (a.pane_id.unwrap_or_default(), a.agent.unwrap_or_default());
            if !agents::names().contains(&name.as_str()) {
                continue;
            }
            let pi: ProcessInfo = self.herdr_json(&["pane", "process-info", "--pane", &id])?;
            let fg = pi
                .process_info
                .and_then(|i| i.foreground_processes)
                .unwrap_or_default();
            if let Some(f) = fg.into_iter().find(|f| f.argv0.as_deref() == Some(&name)) {
                out.push(Pane {
                    id,
                    pid: f.pid.unwrap_or_default(),
                    name,
                    argv: f.argv.unwrap_or_default(),
                    cwd: f.cwd.unwrap_or_default(),
                });
            }
        }
        Ok(out)
    }

    pub(super) fn herdr_read(&self, id: &str) -> io::Result<Vec<u8>> {
        self.stdout_of(
            "herdr",
            &[
                "pane", "read", id, "--source", "visible", "--format", "ansi",
            ],
        )
    }

    pub(super) fn herdr_type(&self, id: &str, cmd: &str) -> io::Result<()> {
        self.stdout_of("herdr", &["pane", "run", id, cmd]).map(drop)
    }
}
