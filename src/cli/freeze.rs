//! `cryopod freeze` and `cryopod thaw`: requests to pods over their control sockets.

use std::collections::HashMap;
use std::time::Duration;

use super::{first_chars, out, parse_duration, title_or_folder};
use crate::state::{self, Pod, Request};

/// A freeze waits up to 20 s for the agent, and may queue behind another request.
const FREEZE_TIMEOUT: Duration = Duration::from_secs(60);
const THAW_TIMEOUT: Duration = Duration::from_secs(15);
/// `--min-idle` when not given.
const MIN_IDLE: Duration = Duration::from_mins(20);

fn title(p: &Pod) -> String {
    first_chars(&title_or_folder(p), 50)
}

fn me() -> i32 {
    i32::try_from(std::process::id()).unwrap_or(0)
}

/// Pods by id text, as the user types them.
fn by_id(pods: &[Pod]) -> HashMap<String, &Pod> {
    pods.iter().map(|p| (p.id.to_string(), p)).collect()
}

pub(super) fn freeze(args: &[String]) -> i32 {
    let mut ids: Vec<String> = Vec::new();
    let (mut idle, mut min_idle) = (None, MIN_IDLE);
    let (mut dry, mut force) = (false, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--idle" | "--min-idle" => {
                let Some(v) = it.next() else {
                    eprintln!("cryopod: {a} needs a duration (90m, 3h, 1d)");
                    return 2;
                };
                let d = match parse_duration(v) {
                    Ok(d) => d,
                    Err(e) => {
                        eprintln!("cryopod: {e}");
                        return 2;
                    }
                };
                if a == "--idle" {
                    idle = Some(d);
                } else {
                    min_idle = d;
                }
            }
            "--dry-run" => dry = true,
            "--force" => force = true,
            // A mistyped flag must stop here: as a pod id it would let the other ids freeze.
            _ if a.starts_with('-') => {
                eprintln!(
                    "cryopod: unknown flag {a} (flags: --idle, --min-idle, --dry-run, --force)"
                );
                return 2;
            }
            _ => ids.push(a.clone()),
        }
    }
    if ids.is_empty() && idle.is_none() {
        eprintln!(
            "usage: cryopod freeze <id> [<id> ...] [--force] | cryopod freeze --idle 3h [--dry-run]"
        );
        return 2;
    }
    // --force skips the idle check, so with --idle it would freeze every pod, busy ones too
    if force && ids.is_empty() {
        eprintln!("cryopod: --force needs pod ids; it cannot be used with --idle alone");
        return 2;
    }
    if let Some(d) = idle {
        min_idle = d;
    }
    let pods = match state::list() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("cryopod: {e}");
            return 1;
        }
    };
    let known = by_id(&pods);
    if ids.is_empty() {
        ids = pods
            .iter()
            .filter(|p| p.state != "frozen")
            .map(|p| p.id.to_string())
            .collect();
    }
    let op = if dry { "check" } else { "freeze" };
    let (mut freed, mut failed) = (0, false);
    for id in &ids {
        let Some(p) = known.get(id) else {
            out(&format!("  {id}: no such pod\n"));
            failed = true;
            continue;
        };
        let req = Request {
            op: op.into(),
            force,
            caller: me(),
            min_idle_seconds: min_idle.as_secs_f64(),
        };
        match ask(id, p, &req) {
            Some(mb) => freed += mb,
            None => failed = true,
        }
    }
    if dry {
        out(&format!("Would free about {freed} MB.\n"));
    } else {
        out(&format!("Freed about {freed} MB.\n"));
    }
    i32::from(failed && idle.is_none())
}

/// Sends a freeze or check to one pod and prints the answer; returns the MB it frees.
fn ask(id: &str, p: &Pod, req: &Request) -> Option<i64> {
    match state::call(p.id, req, FREEZE_TIMEOUT) {
        Err(e) => {
            out(&format!("  {id}: no answer from the pod: {e}\n"));
            None
        }
        Ok(rep) if !rep.ok => {
            out(&format!("  {id}: skipped, {}\n", rep.error));
            None
        }
        Ok(rep) => {
            let (pod, t) = (&rep.pod, title(&rep.pod));
            if req.op == "check" {
                out(&format!(
                    "  would freeze {id}: {}, {} MB  ({t})\n",
                    pod.agent, pod.mb
                ));
            } else {
                out(&format!(
                    "  {id}: frozen, freed about {} MB  ({t})\n",
                    pod.mb
                ));
            }
            Some(pod.mb)
        }
    }
}

pub(super) fn thaw(args: &[String]) -> i32 {
    let all = args.len() == 1 && args[0] == "--all";
    if let Some(a) = args.iter().find(|a| a.starts_with('-')).filter(|_| !all) {
        eprintln!("cryopod: unknown flag {a} (use `cryopod thaw <id>...` or `cryopod thaw --all`)");
        return 2;
    }
    let pods = match state::list() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("cryopod: {e}");
            return 1;
        }
    };
    let known = by_id(&pods);
    let ids: Vec<String> = if args.len() == 1 && args[0] == "--all" {
        let frozen: Vec<String> = pods
            .iter()
            .filter(|p| p.state == "frozen")
            .map(|p| p.id.to_string())
            .collect();
        if frozen.is_empty() {
            out("No frozen pods.\n");
            return 0;
        }
        frozen
    } else {
        args.to_vec()
    };
    if ids.is_empty() {
        eprintln!("usage: cryopod thaw <id> [<id> ...] | cryopod thaw --all");
        return 2;
    }
    let mut code = 0;
    for id in &ids {
        let Some(p) = known.get(id) else {
            out(&format!("  {id}: no such pod\n"));
            code = 1;
            continue;
        };
        let req = Request {
            op: "thaw".into(),
            caller: me(),
            ..Request::default()
        };
        match state::call(p.id, &req, THAW_TIMEOUT) {
            Err(e) => {
                out(&format!("  {id}: no answer from the pod: {e}\n"));
                code = 1;
            }
            Ok(rep) if !rep.ok => {
                out(&format!("  {id}: {}\n", rep.error));
                code = 1;
            }
            Ok(_) => out(&format!("  {id}: thawed  ({})\n", title(p))),
        }
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
    }

    /// A mistyped flag must stop the command, not become a pod id while the real ids freeze.
    #[test]
    fn freeze_rejects_unknown_flags() {
        assert_eq!(freeze(&args(&["--dryrun", "4821"])), 2);
        assert_eq!(freeze(&args(&["--dry-run=true", "4821"])), 2);
        assert_eq!(freeze(&args(&["--min-idle=2h", "4821"])), 2);
        assert_eq!(freeze(&args(&["-f", "4821"])), 2);
    }

    /// `--force` skips the idle check: with a bare `--idle` it would freeze every pod.
    #[test]
    fn freeze_rejects_force_without_ids() {
        assert_eq!(freeze(&args(&["--idle", "3h", "--force"])), 2);
        assert_eq!(freeze(&args(&["--force", "--idle", "3h", "--dry-run"])), 2);
    }

    #[test]
    fn thaw_rejects_unknown_flags() {
        assert_eq!(thaw(&args(&["--al"])), 2);
        assert_eq!(thaw(&args(&["--all", "4821"])), 2);
    }
}
