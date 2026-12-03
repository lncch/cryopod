//! `cryopod forget <id>...`: remove the file a pod left when it was killed without cleanup.
//!
//! Its pid may now belong to another program, so `list` keeps showing it and freezes in its
//! folder refuse. The process table cannot tell a pod from that program; the pod's socket can.
//! The file goes only when nothing listens there.

use std::collections::HashMap;
use std::io;
use std::time::Duration;

use super::out;
use crate::state::{self, Pod, Request};

const ASK_TIMEOUT: Duration = Duration::from_secs(3);

pub(super) fn forget(args: &[String]) -> i32 {
    if args.is_empty() || args.iter().any(|a| a.starts_with('-')) {
        eprintln!("usage: cryopod forget <id> [<id> ...]");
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
    for id in args {
        let Some(p) = known.get(id) else {
            out(&format!("  {id}: no such pod\n"));
            code = 1;
            continue;
        };
        let req = Request {
            op: "status".into(),
            ..Request::default()
        };
        match state::call(p.id, &req, ASK_TIMEOUT) {
            // no socket, or nothing listening on it: no pod is there
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) =>
            {
                state::remove(p.id);
                out(&format!("  {id}: forgotten (no pod answers there)\n"));
            }
            Ok(_) => {
                out(&format!(
                    "  {id}: the pod still answers; to end it, run: cryopod close {id}\n"
                ));
                code = 1;
            }
            // it timed out or hung up: something is there, so the file stays
            Err(e) => {
                out(&format!(
                    "  {id}: kept, its socket did not answer cleanly ({e}); try again\n"
                ));
                code = 1;
            }
        }
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forget_needs_ids_and_takes_no_flags() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(forget(&args(&[])), 2);
        assert_eq!(forget(&args(&["--all"])), 2);
    }
}
