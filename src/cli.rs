//! The command line: dispatch, `run` with its pass-through rules, and `version`.

use std::env;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::help::{self, Help};
use crate::{pod, sys};

/// The version from Cargo.toml.
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The pod re-executes cryopod with argv[0] set to the agent's name (herdr finds agents by
/// process name); these tell the second exec it is the pod and which agent to run.
const POD_ENV: &str = "CRYOPOD_POD";
const AGENT_ENV: &str = "CRYOPOD_AGENT";

const USAGE: &str = "usage:
  cryopod run <agent> [args]        start an agent in a pod
  cryopod list [--json]             pods: id, agent, state, memory, idle, title, why awake
  cryopod freeze <id>... | --idle 3h [--dry-run] [--force] [--min-idle 20m]
  cryopod thaw <id>... | --all
  cryopod adopt [--dry-run] [--include-unverified]
  cryopod alias [--fish]            print aliases for agents found on PATH
  cryopod setup [--yes]             add the alias block to your shell file
  cryopod uninstall                 remove that block
  cryopod version";

/// Runs one command and returns the exit code.
#[expect(
    clippy::needless_pass_by_value,
    reason = "the plan fixes this signature: main hands over its arguments"
)]
pub(crate) fn main(args: Vec<String>) -> i32 {
    if env::var(POD_ENV).is_ok_and(|v| v == "1") && env::var(AGENT_ENV).is_ok_and(|v| !v.is_empty())
    {
        return pod_main(&args);
    }
    let Some((cmd, rest)) = args.split_first() else {
        eprintln!("{USAGE}");
        return 2;
    };
    match cmd.as_str() {
        "run" => run(rest),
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

fn run(args: &[String]) -> i32 {
    let Some((name, rest)) = args.split_first() else {
        eprintln!("usage: cryopod run <agent> [args ...]");
        return 2;
    };
    let Some(bin) = look_path(name) else {
        eprintln!("cryopod: {name}: command not found");
        return 127;
    };
    let agent = base_name(name);
    if !supported(agent)
        || !io::stdin().is_terminal()
        || !io::stdout().is_terminal()
        || !interactive(rest, || help::load(&state_dir(), &bin, &[]))
    {
        let err = sys::exec_as(name, &bin, rest, &[]);
        eprintln!("cryopod: exec {}: {err}", bin.display());
        return 126;
    }
    let err = match env::current_exe() {
        Ok(me) => {
            let env = [
                (POD_ENV.to_owned(), "1".to_owned()),
                (AGENT_ENV.to_owned(), name.clone()),
            ];
            sys::exec_as(agent, &me, rest, &env)
        }
        Err(e) => e,
    };
    eprintln!("cryopod: start pod: {err}");
    1
}

/// The re-executed pod; `args` are the agent's own arguments.
fn pod_main(args: &[String]) -> i32 {
    let name = env::var(AGENT_ENV).unwrap_or_default();
    // The agent and anything it runs (a nested cryopod) must not see these. No other thread
    // exists yet, so nothing reads the environment while it changes.
    env::remove_var(POD_ENV);
    env::remove_var(AGENT_ENV);
    let Some(bin) = look_path(&name) else {
        eprintln!("cryopod: {name}: command not found");
        return 127;
    };
    if !supported(base_name(&name)) {
        eprintln!("cryopod: {name}: not a supported agent");
        return 2;
    }
    pod::run(&name, &bin, args)
}

/// Seam: the agents this build can run in a pod. v0.2.1 asks `agents.New`; the adapters for
/// claude, codex, gemini and opencode replace this in Task 5.
fn supported(agent: &str) -> bool {
    agent == "claude"
}

/// Seam: whether `args` start an interactive session (v0.2.1 `agents.base.Interactive`). A
/// one-shot flag (the ones every adapter shares plus claude's `-p`/`--print`, also in their
/// `--flag=value` form) does not; neither does a subcommand named in the agent's `--help`
/// (`claude mcp list`). `load` reads that help, only when the flags did not decide. The flag
/// list and the per-agent subcommand exceptions move into the adapters in Task 5.
fn interactive(args: &[String], load: impl FnOnce() -> Help) -> bool {
    const ONE_SHOT: [&str; 7] = ["-h", "--help", "-v", "--version", "-V", "-p", "--print"];
    if args
        .iter()
        .any(|a| ONE_SHOT.contains(&a.split_once('=').map_or(a.as_str(), |(flag, _)| flag)))
    {
        return false;
    }
    let h = load();
    !help::positionals(args, &h.flags)
        .first()
        .is_some_and(|word| h.cmds.contains(word))
}

/// Seam: v0.2.1's `state.StateDir`; Task 4 moves it into the state module.
fn state_dir() -> PathBuf {
    if let Some(d) = env::var_os("CRYOPOD_STATE").filter(|d| !d.is_empty()) {
        return PathBuf::from(d);
    }
    if let Some(d) = env::var_os("XDG_STATE_HOME").filter(|d| !d.is_empty()) {
        return Path::new(&d).join("cryopod");
    }
    let home = env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    home.join(".local/state/cryopod")
}

fn base_name(name: &str) -> &str {
    Path::new(name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(name)
}

/// Finds `name` like Go's `exec.LookPath`: a name with a slash is used as is; otherwise the
/// first executable in `PATH` wins, and a match in a relative `PATH` entry is refused.
fn look_path(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        return is_executable(Path::new(name)).then(|| PathBuf::from(name));
    }
    let path = env::var_os("PATH")?;
    let found = env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|p| is_executable(p))?;
    found.is_absolute().then_some(found)
}

fn is_executable(p: &Path) -> bool {
    fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|&a| a.to_owned()).collect()
    }

    #[test]
    fn interactive_rejects_one_shot_flags() {
        for args in [
            &["-p", "hi"][..],
            &["--print=json"],
            &["--model", "x", "-v"],
            &["--version"],
            &["-V"],
            &["-h"],
            &["--help"],
        ] {
            assert!(
                !interactive(&strings(args), || unreachable!("flags decide")),
                "{args:?}"
            );
        }
        for args in [
            &[][..],
            &["--model", "x", "hi"],
            &["--prompt", "x"],
            &["-c"],
        ] {
            assert!(interactive(&strings(args), Help::default), "{args:?}");
        }
    }

    #[test]
    fn interactive_passes_subcommands_through() {
        let h = help::parse(
            "Commands:\n  mcp  Manage servers\n\nOptions:\n  --model <m>  Model\n",
            "claude",
        );
        let load = || h.clone();
        assert!(!interactive(&strings(&["mcp", "list"]), load));
        assert!(!interactive(&strings(&["--model", "x", "mcp"]), load));
        assert!(
            interactive(&strings(&["--model", "mcp"]), load),
            "a flag value is not a subcommand"
        );
        assert!(interactive(&strings(&["fix mcp"]), load));
    }

    #[test]
    fn base_name_strips_dirs() {
        assert_eq!(base_name("/usr/local/bin/claude"), "claude");
        assert_eq!(base_name("./claude"), "claude");
        assert_eq!(base_name("claude"), "claude");
    }
}
