//! cryopod wraps AI coding agents in a PTY pod that can freeze idle sessions to free memory.

mod adopt;
mod agents;
mod cli;
mod config;
mod help;
mod pod;
mod procs;
mod state;
mod sys;
#[cfg(test)]
mod testutil;

fn main() {
    // shortcut: arguments that are not UTF-8 are converted lossily; Go passed the bytes through.
    let args = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    std::process::exit(cli::main(&args));
}
