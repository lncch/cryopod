//! Settings: defaults, then the config file, then the environment.

use std::collections::HashMap;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;

use serde::Deserialize;

/// Settings for one agent.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Config {
    pub(crate) idle_minutes: f64,
    pub(crate) wake_on_focus: bool,
}

#[derive(Default, Deserialize)]
struct Section {
    idle_minutes: Option<f64>,
    wake_on_focus: Option<bool>,
}

#[derive(Default, Deserialize)]
struct File {
    #[serde(flatten)]
    top: Section,
    #[serde(default)]
    agents: HashMap<String, Section>,
}

/// `$XDG_CONFIG_HOME/cryopod/config.toml`, else `$HOME/.config/cryopod/config.toml`.
fn path(getenv: &dyn Fn(&str) -> Option<OsString>) -> PathBuf {
    if let Some(d) = getenv("XDG_CONFIG_HOME").filter(|d| !d.is_empty()) {
        return PathBuf::from(d).join("cryopod/config.toml");
    }
    PathBuf::from(getenv("HOME").unwrap_or_default()).join(".config/cryopod/config.toml")
}

/// Settings for one agent. A missing or broken file means defaults.
pub(crate) fn load(agent: &str) -> Config {
    load_with(agent, &|k| env::var_os(k))
}

/// [`load`] with the environment passed in, so tests need no process-wide `set_var`.
fn load_with(agent: &str, getenv: &dyn Fn(&str) -> Option<OsString>) -> Config {
    let mut c = Config::default();
    // only Claude shows a reliable busy signal, so only it takes top-level idle_minutes and the env var
    let auto_freeze = agent == "claude";
    if agent == "claude" {
        c.idle_minutes = 30.0;
    }
    let parsed = fs::read_to_string(path(getenv))
        .ok()
        .and_then(|t| toml::from_str::<File>(&t).ok());
    if let Some(f) = parsed {
        if let Some(v) = f.top.idle_minutes.filter(|_| auto_freeze) {
            c.idle_minutes = v;
        }
        if let Some(v) = f.top.wake_on_focus {
            c.wake_on_focus = v;
        }
        if let Some(a) = f.agents.get(agent) {
            c.idle_minutes = a.idle_minutes.unwrap_or(c.idle_minutes);
            c.wake_on_focus = a.wake_on_focus.unwrap_or(c.wake_on_focus);
        }
    }
    let env_idle = getenv("CRYOPOD_IDLE_MINUTES").and_then(|v| v.to_str()?.parse::<f64>().ok());
    if let Some(v) = env_idle.filter(|_| auto_freeze) {
        c.idle_minutes = v;
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;
    use std::ffi::OsString;
    use std::fs;

    /// A config dir holding `body` (when not empty) and an env that points at it.
    fn setup(body: &str, idle_env: Option<&str>) -> (TempDir, impl Fn(&str) -> Option<OsString>) {
        let d = TempDir::new();
        if !body.is_empty() {
            fs::create_dir_all(d.path().join("cryopod")).expect("mkdir");
            fs::write(d.path().join("cryopod/config.toml"), body).expect("write");
        }
        let (xdg, idle) = (
            d.path().as_os_str().to_owned(),
            idle_env.map(OsString::from),
        );
        let env = move |k: &str| match k {
            "XDG_CONFIG_HOME" => Some(xdg.clone()),
            "CRYOPOD_IDLE_MINUTES" => idle.clone(),
            _ => None,
        };
        (d, env)
    }

    #[test]
    fn config_layers() {
        let body = "idle_minutes = 10\nwake_on_focus = true\n[agents.codex]\nidle_minutes = 5\n";
        let (_d, env) = setup(body, None);
        for (agent, want) in [
            ("claude", 10.0),
            ("codex", 5.0),
            ("gemini", 0.0),
            ("opencode", 0.0),
            ("other", 0.0),
        ] {
            assert!(
                (load_with(agent, &env).idle_minutes - want).abs() < f64::EPSILON,
                "{agent}"
            );
        }
        assert!(
            load_with("gemini", &env).wake_on_focus,
            "top-level wake_on_focus applies"
        );
        let (_d, env) = setup(body, Some("2"));
        assert!((load_with("claude", &env).idle_minutes - 2.0).abs() < f64::EPSILON);
        // the env var applies only where auto-freeze is on by default; [agents.codex] still decides codex
        assert!((load_with("codex", &env).idle_minutes - 5.0).abs() < f64::EPSILON);
        assert!(load_with("gemini", &env).idle_minutes.abs() < f64::EPSILON);
    }

    #[test]
    fn config_defaults() {
        let (_d, env) = setup("", None);
        let c = load_with("claude", &env);
        assert!((c.idle_minutes - 30.0).abs() < f64::EPSILON && !c.wake_on_focus);
        for a in ["codex", "gemini", "opencode"] {
            let c = load_with(a, &env);
            assert!(
                c.idle_minutes.abs() < f64::EPSILON && !c.wake_on_focus,
                "{a}"
            );
        }
    }

    /// Only Claude shows a reliable busy signal: the top-level value and the env var never turn
    /// auto-freeze on for another agent, but its own section does.
    #[test]
    fn config_auto_freeze_is_claude_only() {
        for a in ["hermes", "kimi", "grok", "qwen", "kilo"] {
            let (_d, env) = setup("idle_minutes = 10\n", Some("2"));
            assert!(load_with(a, &env).idle_minutes.abs() < f64::EPSILON, "{a}");
            let (_d, env) = setup(
                &format!("idle_minutes = 10\n[agents.{a}]\nidle_minutes = 7\n"),
                Some("2"),
            );
            assert!(
                (load_with(a, &env).idle_minutes - 7.0).abs() < f64::EPSILON,
                "{a}"
            );
        }
    }

    #[test]
    fn config_bad_file_falls_back() {
        let (_d, env) = setup("idle_minutes = [", None);
        assert!((load_with("claude", &env).idle_minutes - 30.0).abs() < f64::EPSILON);
    }

    #[test]
    fn config_path_uses_home_without_xdg() {
        let env = |k: &str| (k == "HOME").then(|| OsString::from("/h"));
        assert_eq!(
            path(&env),
            std::path::PathBuf::from("/h/.config/cryopod/config.toml")
        );
    }

    #[test]
    fn load_reads_the_process_env() {
        let _env = crate::testutil::env_lock();
        let d = TempDir::new();
        std::env::set_var("XDG_CONFIG_HOME", d.path());
        fs::create_dir_all(d.path().join("cryopod")).expect("mkdir");
        fs::write(
            d.path().join("cryopod/config.toml"),
            "wake_on_focus = true\n",
        )
        .expect("write");
        assert!(load("claude").wake_on_focus);
        std::env::remove_var("XDG_CONFIG_HOME");
    }
}
