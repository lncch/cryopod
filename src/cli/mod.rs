//! The command line: dispatch, `audit`, `run` with its pass-through rules, `list`, `freeze`, `thaw`,
//! `adopt`, `alias`, `setup`, `uninstall` and `version`.

mod adopt;
mod audit;
mod close;
mod config;
mod forget;
mod freeze;
mod list;
mod pause;
mod pin;
mod run;
#[cfg(unix)]
mod setup;
mod status;

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::state::Pod;

/// The version from Cargo.toml.
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The pod re-executes cryopod with argv[0] set to the agent's name (herdr finds agents by
/// process name); these tell the second exec it is the pod and which agent to run.
const POD_ENV: &str = "CRYOPOD_POD";
const AGENT_ENV: &str = "CRYOPOD_AGENT";

const USAGE: &str = "usage:
  cryopod run <agent> [args]        start an agent in a pod
  cryopod list [--json]             pods: id, agent, state, memory, idle, title, why awake
  cryopod status [--json]           summary: auto-freeze state, pod counts, memory saved
  cryopod audit [--json]            running agents, their memory, which are outside cryopod
  cryopod freeze <id>... [--force] [--min-idle 20m] | --idle 3h [--dry-run]
  cryopod thaw <id>... | --all
  cryopod pause [--for 2h]          pause auto-freeze (alias: off)
  cryopod resume                    resume auto-freeze (alias: on)
  cryopod pin <id>...               keep pod(s) from auto-freezing
  cryopod unpin <id>...             allow pinned pod(s) to auto-freeze again
  cryopod close <id>... [--force]   close frozen pod(s) cleanly
  cryopod prune [--idle 24h] [--dry-run]
  cryopod forget <id>...            remove a dead pod's leftover file
  cryopod config [path | get <k> | set <k> <v>]
  cryopod adopt [--dry-run] [--include-unverified]
  cryopod alias [--fish]            print aliases for agents found on PATH
  cryopod setup [--yes]             add the alias block to your shell file
  cryopod uninstall                 remove that block
  cryopod version";

/// Runs one command and returns the exit code.
pub(crate) fn main(args: &[String]) -> i32 {
    if env::var(POD_ENV).is_ok_and(|v| v == "1") && env::var(AGENT_ENV).is_ok_and(|v| !v.is_empty())
    {
        return run::pod_main(args);
    }
    let Some((cmd, rest)) = args.split_first() else {
        eprintln!("{USAGE}");
        return 2;
    };
    match cmd.as_str() {
        "audit" => audit::audit(rest),
        "run" => run::run(rest),
        "list" | "ls" => list::list(rest),
        "status" => status::status(rest),
        "freeze" => freeze::freeze(rest),
        "thaw" => freeze::thaw(rest),
        "pause" | "off" => pause::pause(rest),
        "resume" | "on" => pause::resume(rest),
        "pin" => pin::pin(rest),
        "unpin" => pin::unpin(rest),
        "close" => close::close(rest),
        "prune" => close::prune(rest),
        "forget" => forget::forget(rest),
        "config" => config::config_cmd(rest),
        "adopt" => adopt::adopt(rest),
        #[cfg(unix)]
        "alias" => setup::alias(rest),
        #[cfg(unix)]
        "setup" => setup::setup(rest),
        #[cfg(unix)]
        "uninstall" => setup::uninstall(rest),
        #[cfg(windows)]
        "alias" | "setup" | "uninstall" => {
            eprintln!("cryopod {cmd} is not supported on Windows yet; run `cryopod run claude`");
            1
        }
        "version" | "--version" | "-V" => {
            // A closed stdout is not worth a panic (and an abort) here.
            let _ = writeln!(io::stdout(), "cryopod {VERSION}");
            0
        }
        "help" | "-h" | "--help" => {
            let _ = writeln!(io::stdout(), "{USAGE}");
            0
        }
        _ => {
            eprintln!("{USAGE}");
            2
        }
    }
}

/// Prints `s` to stdout; a closed stdout is ignored rather than a panic.
fn out(s: &str) {
    let _ = io::stdout().write_all(s.as_bytes());
}

fn base_name(name: &str) -> &str {
    Path::new(name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(name)
}

/// The pod's title, else its folder's name.
fn title_or_folder(p: &Pod) -> String {
    if p.title.is_empty() {
        base_name(&p.cwd).to_owned()
    } else {
        p.title.clone()
    }
}

/// The first `n` characters of `s` (Go: `string([]rune(s)[:n])`).
fn first_chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Reads 90m, 3h, 1d, 30s; a bare number is minutes (as in v0.1).
fn parse_duration(s: &str) -> Result<Duration, String> {
    let bad = || format!("bad duration: {s} (try 90m, 3h or 1d)");
    let text = s.trim().to_lowercase();
    let end = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(text.len());
    let (num, rest) = text.split_at(end);
    // Go's regex: digits, then optionally a dot and more digits.
    let well_formed = match num.split_once('.') {
        Some((whole, frac)) => !whole.is_empty() && !frac.is_empty() && !frac.contains('.'),
        None => !num.is_empty(),
    };
    if !well_formed || !num.bytes().next().is_some_and(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    let unit = match rest.trim_start_matches([' ', '\t', '\n', '\r', '\x0c']) {
        "s" => 1.0,
        "m" | "" => 60.0,
        "h" => 3600.0,
        "d" => 86400.0,
        _ => return Err(bad()),
    };
    let count: f64 = num.parse().map_err(|_| bad())?;
    Ok(Duration::try_from_secs_f64(count * unit).unwrap_or(Duration::MAX))
}

/// Finds `name` like Go's `exec.LookPath`: a name with a slash is used as is; otherwise the
/// first executable in `PATH` wins, and a match in a relative `PATH` entry is refused.
pub(crate) fn look_path(name: &str) -> Option<PathBuf> {
    if has_dir_part(name) {
        return is_executable(Path::new(name)).then(|| PathBuf::from(name));
    }
    look_path_in(name, &env::var_os("PATH")?)
}

/// [`look_path`] over an explicit `PATH` value (tests and `adopt` pass their own).
pub(crate) fn look_path_in(name: &str, path: &OsStr) -> Option<PathBuf> {
    if has_dir_part(name) {
        return is_executable(Path::new(name)).then(|| PathBuf::from(name));
    }
    let found = env::split_paths(path)
        .flat_map(|dir| candidates(dir.join(name)))
        .find(|p| is_executable(p))?;
    found.is_absolute().then_some(found)
}

#[cfg(unix)]
fn has_dir_part(name: &str) -> bool {
    name.contains('/')
}

#[cfg(windows)]
fn has_dir_part(name: &str) -> bool {
    name.contains(['/', '\\'])
}

#[cfg(unix)]
fn candidates(p: PathBuf) -> impl Iterator<Item = PathBuf> {
    std::iter::once(p)
}

/// Windows: the name as given, then with each runnable extension (the PATHEXT ones `CreateProcess`
/// can start; `.ps1` is not one of them).
#[cfg(windows)]
fn candidates(p: PathBuf) -> impl Iterator<Item = PathBuf> {
    const EXTS: [&str; 4] = ["exe", "com", "cmd", "bat"];
    let with_ext = EXTS.map(|e| {
        let mut s = p.clone().into_os_string();
        s.push(".");
        s.push(e);
        PathBuf::from(s)
    });
    std::iter::once(p).chain(with_ext)
}

#[cfg(unix)]
fn is_executable(p: &Path) -> bool {
    fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Windows: a regular file with an extension `CreateProcess` runs.
#[cfg(windows)]
fn is_executable(p: &Path) -> bool {
    const RUNNABLE: [&str; 4] = ["exe", "com", "cmd", "bat"];
    fs::metadata(p).is_ok_and(|m| m.is_file())
        && p.extension()
            .and_then(OsStr::to_str)
            .is_some_and(|e| RUNNABLE.iter().any(|r| r.eq_ignore_ascii_case(e)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_name_strips_dirs() {
        assert_eq!(base_name("/usr/local/bin/claude"), "claude");
        assert_eq!(base_name("./claude"), "claude");
        assert_eq!(base_name("claude"), "claude");
    }

    #[test]
    fn parse_duration_units() {
        let s = Duration::from_secs;
        for (text, want) in [
            ("30s", s(30)),
            ("90m", s(5400)),
            ("90", s(5400)),
            ("3h", s(10_800)),
            ("1d", s(86_400)),
            (" 1.5 H ", s(5400)),
            ("2 m", s(120)),
        ] {
            assert_eq!(parse_duration(text), Ok(want), "{text:?}");
        }
        for text in ["", "h", "3w", ".5h", "5.h", "1.2.3m", "-1h", "3hh"] {
            assert_eq!(
                parse_duration(text),
                Err(format!("bad duration: {text} (try 90m, 3h or 1d)")),
                "{text:?}"
            );
        }
    }

    #[test]
    fn first_chars_counts_characters_not_bytes() {
        assert_eq!(first_chars("حنش dev", 3), "حنش");
        assert_eq!(first_chars("ab", 5), "ab");
    }
}
