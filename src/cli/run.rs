//! `cryopod run`: pass the agent through, or re-execute cryopod as its pod.

use std::env;
use std::io::{self, IsTerminal};

use super::{base_name, look_path, AGENT_ENV, POD_ENV};
use crate::{agents, config, pod, state, sys};

pub(super) fn run(args: &[String]) -> i32 {
    let Some((name, rest)) = args.split_first() else {
        eprintln!("usage: cryopod run <agent> [args ...]");
        return 2;
    };
    let Some(bin) = look_path(name) else {
        eprintln!("cryopod: {name}: command not found");
        return 127;
    };
    let agent = base_name(name);
    let adapter = agents::new(agent, &bin, &state::state_dir());
    let pod_it = adapter.is_some_and(|a| {
        io::stdin().is_terminal() && io::stdout().is_terminal() && a.interactive(rest)
    });
    if !pod_it {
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
pub(super) fn pod_main(args: &[String]) -> i32 {
    let name = env::var(AGENT_ENV).unwrap_or_default();
    // The agent and anything it runs (a nested cryopod) must not see these. No other thread
    // exists yet, so nothing reads the environment while it changes.
    env::remove_var(POD_ENV);
    env::remove_var(AGENT_ENV);
    let Some(bin) = look_path(&name) else {
        eprintln!("cryopod: {name}: command not found");
        return 127;
    };
    let Some(agent) = agents::new(base_name(&name), &bin, &state::state_dir()) else {
        eprintln!("cryopod: {name}: not a supported agent");
        return 2;
    };
    let cfg = config::load(agent.name());
    pod::run(agent, &name, args, cfg)
}
