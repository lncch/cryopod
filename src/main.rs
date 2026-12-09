//! cryopod wraps AI coding agents in a PTY pod that can freeze idle sessions to free memory.

#[cfg(unix)]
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
    // Every path reads $HOME, which OpenSSH sets but a Windows desktop session does not.
    // Set once here, before any thread starts; agents get the folder they use anyway.
    #[cfg(windows)]
    if std::env::var_os("HOME").is_none_or(|h| h.is_empty()) {
        if let Some(profile) = std::env::var_os("USERPROFILE") {
            std::env::set_var("HOME", profile);
        }
    }
    // shortcut: arguments that are not UTF-8 are converted lossily; Go passed the bytes through.
    let args = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    std::process::exit(cli::main(&args));
}
