//! `cryopod config [path | get <key> | set <key> <value>]`: view or edit `config.toml`.

use std::fmt::Write as _;

use super::out;
use crate::config;

const USAGE: &str = "usage:
  cryopod config                    show current settings
  cryopod config path               print config file path
  cryopod config get <key>          read one setting
  cryopod config set <key> <value>  update config.toml";

pub(super) fn config_cmd(args: &[String]) -> i32 {
    let path = config::config_path();
    let Some((sub, rest)) = args.split_first() else {
        let f = match config::load_file_at(&path) {
            Ok(f) => f,
            Err(e) => {
                eprintln!("cryopod: {e}");
                return 1;
            }
        };
        out(&render(&path.display().to_string(), &f));
        return 0;
    };
    match sub.as_str() {
        "path" if rest.is_empty() => {
            out(&format!("{}\n", path.display()));
            0
        }
        "get" if rest.len() == 1 => {
            let f = match config::load_file_at(&path) {
                Ok(f) => f,
                Err(e) => {
                    eprintln!("cryopod: {e}");
                    return 1;
                }
            };
            match config::get_key(&f, &rest[0]) {
                Ok(v) => {
                    out(&format!("{v}\n"));
                    0
                }
                Err(e) => {
                    eprintln!("cryopod: {e}");
                    2
                }
            }
        }
        "set" if rest.len() == 2 => match config::set_in(&path, &rest[0], &rest[1]) {
            Ok(backup) => {
                if let Some(b) = backup {
                    out(&format!(
                        "Your old file (comments and other lines are not kept) is at {}\n",
                        b.display()
                    ));
                }
                out(&format!(
                    "Set {} = {} in {}\n",
                    rest[0],
                    rest[1],
                    path.display()
                ));
                0
            }
            Err(config::SetError::Input(e)) => {
                eprintln!("cryopod: {e}");
                2
            }
            Err(config::SetError::Io(e)) => {
                eprintln!("cryopod: {e}");
                1
            }
        },
        _ => {
            eprintln!("{USAGE}");
            2
        }
    }
}

fn render(path: &str, f: &config::File) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "Config file   : {path}");
    let idle = config::get_key(f, "idle_minutes").unwrap_or_else(|_| "30".into());
    let wake = config::get_key(f, "wake_on_focus").unwrap_or_else(|_| "false".into());
    let _ = writeln!(s, "idle_minutes  : {idle} (claude default; 0 = off)");
    let _ = writeln!(s, "wake_on_focus : {wake}");
    if !f.agents.is_empty() {
        s.push_str("\nAgent overrides:\n");
        for (name, sec) in &f.agents {
            let mut parts = Vec::new();
            if let Some(v) = sec.idle_minutes {
                parts.push(format!("idle_minutes={v}"));
            }
            if let Some(v) = sec.wake_on_focus {
                parts.push(format!("wake_on_focus={v}"));
            }
            if !parts.is_empty() {
                let _ = writeln!(s, "  {name}: {}", parts.join(", "));
            }
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn config_rejects_bad_subcommands() {
        assert_eq!(config_cmd(&args(&["bogus"])), 2, "unknown subcommand");
        assert_eq!(config_cmd(&args(&["get"])), 2, "get needs key");
        assert_eq!(
            config_cmd(&args(&["set", "idle_minutes"])),
            2,
            "set needs value"
        );
    }
}
