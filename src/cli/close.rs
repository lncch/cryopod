//! `cryopod close <id>... [--force]` and `cryopod prune [--idle 24h] [--dry-run]`:
//! cleanly close frozen pods from the terminal.

use std::collections::HashMap;
use std::time::{Duration, SystemTime};

use super::{first_chars, out, parse_duration, title_or_folder};
use crate::pod::safety::{ago, Force};
use crate::state::{self, Pod, Request};

const CLOSE_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_PRUNE_IDLE: Duration = Duration::from_hours(24);

fn me() -> i32 {
    i32::try_from(std::process::id()).unwrap_or(0)
}

pub(super) fn close(args: &[String]) -> i32 {
    let mut ids: Vec<String> = Vec::new();
    let mut force = Force::No;
    for a in args {
        match a.as_str() {
            "--force" => force = Force::Yes,
            _ if a.starts_with('-') => {
                eprintln!("cryopod: unknown flag {a} (flags: --force)");
                return 2;
            }
            _ => ids.push(a.clone()),
        }
    }
    if ids.is_empty() {
        eprintln!("usage: cryopod close <id> [<id> ...] [--force]");
        return 2;
    }
    let pods = match state::list() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("cryopod: {e}");
            return 1;
        }
    };
    let known: HashMap<String, &Pod> = pods.iter().map(|p| (p.id.to_string(), p)).collect();
    let mut code = 0;
    for id in &ids {
        let Some(p) = known.get(id) else {
            out(&format!("  {id}: no such pod\n"));
            code = 1;
            continue;
        };
        if !close_one(id, p, force) {
            code = 1;
        }
    }
    code
}

pub(super) fn prune(args: &[String]) -> i32 {
    let mut min_idle = DEFAULT_PRUNE_IDLE;
    let mut dry = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--idle" => {
                let Some(v) = it.next() else {
                    eprintln!("cryopod: --idle needs a duration (12h, 1d, 3d)");
                    return 2;
                };
                match parse_duration(v) {
                    Ok(d) => min_idle = d,
                    Err(e) => {
                        eprintln!("cryopod: {e}");
                        return 2;
                    }
                }
            }
            "--dry-run" => dry = true,
            _ => {
                eprintln!("usage: cryopod prune [--idle 24h] [--dry-run]");
                return 2;
            }
        }
    }
    let pods = match state::list() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("cryopod: {e}");
            return 1;
        }
    };
    let now = SystemTime::now();
    let targets: Vec<(&Pod, Duration)> = pods
        .iter()
        .filter(|p| p.state == "frozen")
        .filter_map(|p| {
            let frozen_at = p.frozen_at?;
            let age = now
                .duration_since(SystemTime::from(frozen_at))
                .unwrap_or_default();
            (age >= min_idle).then_some((p, age))
        })
        .collect();
    if targets.is_empty() {
        out(&format!("No frozen pods older than {}.\n", ago(min_idle)));
        return 0;
    }
    let mut closed = 0usize;
    let mut failed = false;
    for (p, age) in targets {
        let id = p.id.to_string();
        let t = first_chars(&title_or_folder(p), 50);
        if dry {
            out(&format!(
                "  would close {id}: {}, frozen {}  ({t})\n",
                p.agent,
                ago(age)
            ));
            closed += 1;
        } else if close_one(&id, p, Force::No) {
            closed += 1;
        } else {
            failed = true;
        }
    }
    if dry {
        out(&format!("Would close {closed} frozen pod(s).\n"));
    } else {
        out(&format!("Closed {closed} frozen pod(s).\n"));
    }
    i32::from(failed)
}

fn close_one(id: &str, p: &Pod, force: Force) -> bool {
    let req = Request {
        op: "close".into(),
        force: force == Force::Yes,
        caller: me(),
        ..Request::default()
    };
    match state::call(p.id, &req, CLOSE_TIMEOUT) {
        Err(e) => {
            out(&format!("  {id}: no answer from the pod: {e}\n"));
            false
        }
        Ok(rep) if !rep.ok => {
            out(&format!("  {id}: skipped, {}\n", rep.error));
            false
        }
        Ok(_) => {
            let t = first_chars(&title_or_folder(p), 50);
            out(&format!("  {id}: closed  ({t})\n"));
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn close_and_prune_validate_args() {
        assert_eq!(close(&args(&[])), 2, "close needs ids");
        assert_eq!(
            close(&args(&["--bogus", "123"])),
            2,
            "close rejects bad flag"
        );
        assert_eq!(prune(&args(&["--idle"])), 2, "prune --idle needs value");
        assert_eq!(prune(&args(&["--force"])), 2, "prune rejects --force");
    }
}
