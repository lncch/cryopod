//! `cryopod pin <id>...` and `cryopod unpin <id>...`: keep specific pods from auto-freezing.

use std::collections::HashMap;
use std::time::Duration;

use super::{first_chars, out, title_or_folder};
use crate::pod::safety::UserPin;
use crate::state::{self, Pod, Request};

const PIN_TIMEOUT: Duration = Duration::from_secs(10);

fn me() -> i32 {
    i32::try_from(std::process::id()).unwrap_or(0)
}

pub(super) fn pin(args: &[String]) -> i32 {
    set_pin(args, UserPin::Yes)
}

pub(super) fn unpin(args: &[String]) -> i32 {
    set_pin(args, UserPin::No)
}

fn set_pin(args: &[String], mode: UserPin) -> i32 {
    let op = if mode == UserPin::Yes { "pin" } else { "unpin" };
    if args.is_empty() || args.iter().any(|a| a.starts_with('-')) {
        eprintln!("usage: cryopod {op} <id> [<id> ...]");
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
            op: op.into(),
            caller: me(),
            ..Request::default()
        };
        match state::call(p.id, &req, PIN_TIMEOUT) {
            Err(e) => {
                out(&format!("  {id}: no answer from the pod: {e}\n"));
                code = 1;
            }
            Ok(rep) if !rep.ok => {
                out(&format!("  {id}: {}\n", rep.error));
                code = 1;
            }
            Ok(_) => {
                let verb = if mode == UserPin::Yes {
                    "pinned"
                } else {
                    "unpinned"
                };
                let t = first_chars(&title_or_folder(p), 50);
                out(&format!("  {id}: {verb}  ({t})\n"));
            }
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

    #[test]
    fn pin_and_unpin_validate_args() {
        assert_eq!(pin(&args(&[])), 2, "pin needs ids");
        assert_eq!(pin(&args(&["--all"])), 2, "pin rejects unknown flag");
        assert_eq!(unpin(&args(&[])), 2, "unpin needs ids");
        assert_eq!(unpin(&args(&["-x"])), 2, "unpin rejects unknown flag");
    }
}
