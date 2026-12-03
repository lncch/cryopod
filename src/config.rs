//! Settings: defaults, then the config file, then the environment.

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Settings for one agent.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Config {
    pub(crate) idle_minutes: f64,
    pub(crate) wake_on_focus: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub(crate) struct Section {
    pub(crate) idle_minutes: Option<f64>,
    pub(crate) wake_on_focus: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub(crate) struct File {
    #[serde(flatten)]
    pub(crate) top: Section,
    #[serde(default)]
    pub(crate) agents: BTreeMap<String, Section>,
}

/// `$XDG_CONFIG_HOME/cryopod/config.toml`, else `$HOME/.config/cryopod/config.toml`.
fn path(getenv: &dyn Fn(&str) -> Option<OsString>) -> PathBuf {
    if let Some(d) = getenv("XDG_CONFIG_HOME").filter(|d| !d.is_empty()) {
        return PathBuf::from(d).join("cryopod/config.toml");
    }
    PathBuf::from(getenv("HOME").unwrap_or_default()).join(".config/cryopod/config.toml")
}

pub(crate) fn config_path() -> PathBuf {
    path(&|k| env::var_os(k))
}

/// Loads `config.toml` for editing; returns default when missing, or an error when invalid TOML.
pub(crate) fn load_file_at(p: &Path) -> Result<File, String> {
    match fs::read_to_string(p) {
        Ok(text) => toml::from_str::<File>(&text).map_err(|e| format!("{}: {e}", p.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(File::default()),
        Err(e) => Err(format!("{}: {e}", p.display())),
    }
}

/// Formats `File` as clean TOML.
pub(crate) fn format_file(f: &File) -> String {
    let mut out = String::new();
    if let Some(v) = f.top.idle_minutes {
        let _ = writeln!(out, "idle_minutes = {}", fmt_num(v));
    }
    if let Some(v) = f.top.wake_on_focus {
        let _ = writeln!(out, "wake_on_focus = {v}");
    }
    for (name, sec) in &f.agents {
        if sec.idle_minutes.is_none() && sec.wake_on_focus.is_none() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        let _ = writeln!(out, "[agents.{name}]");
        if let Some(v) = sec.idle_minutes {
            let _ = writeln!(out, "idle_minutes = {}", fmt_num(v));
        }
        if let Some(v) = sec.wake_on_focus {
            let _ = writeln!(out, "wake_on_focus = {v}");
        }
    }
    out
}

fn fmt_num(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{v:.0}")
    } else {
        format!("{v}")
    }
}

pub(crate) fn save_file_at(p: &Path, f: &File) -> io::Result<()> {
    // write through a symlink to its file, and replace it whole: never a half-written file
    let p = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let dir = p.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".config.toml.{}.tmp", std::process::id()));
    let done = fs::write(&tmp, format_file(f)).and_then(|()| fs::rename(&tmp, &p));
    if done.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    done
}

/// Why `set_in` failed: a bad key or value (the user's), or the file system.
#[derive(Debug)]
pub(crate) enum SetError {
    Input(String),
    Io(String),
}

/// Sets one key in the file at `p`. The file is rewritten from what cryopod reads, so comments
/// and lines it does not know would be lost: then the old file is copied to `<p>.bak` first.
/// Returns the backup's path when one was written.
pub(crate) fn set_in(p: &Path, key: &str, value: &str) -> Result<Option<PathBuf>, SetError> {
    let mut f = load_file_at(p).map_err(SetError::Io)?;
    set_key(&mut f, key, value).map_err(SetError::Input)?;
    let old = fs::read_to_string(p).unwrap_or_default();
    let io = |e: io::Error| SetError::Io(format!("{}: {e}", p.display()));
    let mut backup = None;
    let kept = load_file_at(p).map(|f| format_file(&f)).unwrap_or_default();
    if !old.is_empty() && old != kept {
        let bak = p.with_extension("toml.bak");
        fs::copy(p, &bak).map_err(io)?;
        backup = Some(bak);
    }
    save_file_at(p, &f).map_err(io)?;
    Ok(backup)
}

fn parse_idle(value: &str) -> Result<f64, String> {
    let v: f64 = value
        .trim()
        .parse()
        .map_err(|_| format!("bad idle_minutes: {value} (expected a number >= 0)"))?;
    if !v.is_finite() || v < 0.0 {
        return Err(format!(
            "bad idle_minutes: {value} (expected a number >= 0)"
        ));
    }
    Ok(v)
}

fn parse_bool(value: &str) -> Result<bool, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        _ => Err(format!("bad boolean: {value} (use true or false)")),
    }
}

fn valid_agent(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Updates one key in `f` (`idle_minutes`, `wake_on_focus`, `agents.<name>.idle_minutes`, `agents.<name>.wake_on_focus`).
pub(crate) fn set_key(f: &mut File, key: &str, value: &str) -> Result<(), String> {
    match key {
        "idle_minutes" => {
            f.top.idle_minutes = Some(parse_idle(value)?);
            Ok(())
        }
        "wake_on_focus" => {
            f.top.wake_on_focus = Some(parse_bool(value)?);
            Ok(())
        }
        _ => {
            let parts: Vec<&str> = key.split('.').collect();
            if parts.len() == 3 && parts[0] == "agents" && valid_agent(parts[1]) {
                let sec = f.agents.entry(parts[1].to_owned()).or_default();
                match parts[2] {
                    "idle_minutes" => {
                        sec.idle_minutes = Some(parse_idle(value)?);
                        return Ok(());
                    }
                    "wake_on_focus" => {
                        sec.wake_on_focus = Some(parse_bool(value)?);
                        return Ok(());
                    }
                    _ => {}
                }
            }
            Err(format!(
                "unknown key: {key} (use idle_minutes, wake_on_focus, agents.<name>.idle_minutes, or agents.<name>.wake_on_focus)"
            ))
        }
    }
}

/// Reads the effective value for one key.
pub(crate) fn get_key(f: &File, key: &str) -> Result<String, String> {
    match key {
        "idle_minutes" => Ok(fmt_num(f.top.idle_minutes.unwrap_or(30.0))),
        "wake_on_focus" => Ok(f.top.wake_on_focus.unwrap_or(false).to_string()),
        _ => {
            let parts: Vec<&str> = key.split('.').collect();
            if parts.len() == 3 && parts[0] == "agents" && valid_agent(parts[1]) {
                let agent = parts[1];
                let base_idle = if agent == "claude" {
                    f.top.idle_minutes.unwrap_or(30.0)
                } else {
                    0.0
                };
                let base_wake = f.top.wake_on_focus.unwrap_or(false);
                let sec = f.agents.get(agent);
                match parts[2] {
                    "idle_minutes" => {
                        let v = sec.and_then(|s| s.idle_minutes).unwrap_or(base_idle);
                        return Ok(fmt_num(v));
                    }
                    "wake_on_focus" => {
                        let v = sec.and_then(|s| s.wake_on_focus).unwrap_or(base_wake);
                        return Ok(v.to_string());
                    }
                    _ => {}
                }
            }
            Err(format!(
                "unknown key: {key} (use idle_minutes, wake_on_focus, agents.<name>.idle_minutes, or agents.<name>.wake_on_focus)"
            ))
        }
    }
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
    let file = path(getenv);
    let parsed = fs::read_to_string(&file).ok().and_then(|t| {
        toml::from_str::<File>(&t)
            .map_err(|e| {
                // one bad value drops the whole file: say so instead of silently using defaults
                eprintln!("cryopod: ignoring {}: {}", file.display(), e.message());
            })
            .ok()
    });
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

    /// `config set` rewrites the file from what cryopod reads: comments and lines it does not
    /// know would be lost, so the old file is kept first. A file in its own format is not.
    #[test]
    fn set_in_keeps_a_backup_when_the_rewrite_drops_text() {
        let d = TempDir::new();
        let p = d.path().join("cryopod/config.toml");
        fs::create_dir_all(d.path().join("cryopod")).expect("mkdir");
        let old = "# keep me\nidle_minutes = 30\nmystery = 1\n";
        fs::write(&p, old).expect("write");
        let bak = set_in(&p, "wake_on_focus", "true").expect("set");
        let bak = bak.expect("a backup when text would be lost");
        assert_eq!(fs::read_to_string(&bak).expect("read bak"), old);
        let f = load_file_at(&p).expect("reload");
        assert_eq!(f.top.wake_on_focus, Some(true));
        assert_eq!(f.top.idle_minutes, Some(30.0));
        // now in cryopod's own format: no second backup
        assert_eq!(set_in(&p, "idle_minutes", "45").expect("set"), None);
        assert!(set_in(&p, "idle_minutes", "-1").is_err());
        assert_eq!(
            get_key(&load_file_at(&p).expect("reload"), "idle_minutes").expect("get"),
            "45"
        );
    }

    #[test]
    fn set_and_get_keys_roundtrip_on_disk() {
        let d = TempDir::new();
        let p = d.path().join("cryopod/config.toml");
        let mut f = load_file_at(&p).expect("missing file is empty default");
        set_key(&mut f, "idle_minutes", "45").expect("set top idle");
        set_key(&mut f, "wake_on_focus", "true").expect("set wake");
        set_key(&mut f, "agents.codex.idle_minutes", "20").expect("set codex idle");
        save_file_at(&p, &f).expect("save");

        let reloaded = load_file_at(&p).expect("reload");
        assert_eq!(
            get_key(&reloaded, "idle_minutes").expect("get"),
            "45",
            "top idle"
        );
        assert_eq!(
            get_key(&reloaded, "wake_on_focus").expect("get"),
            "true",
            "wake"
        );
        assert_eq!(
            get_key(&reloaded, "agents.codex.idle_minutes").expect("get"),
            "20",
            "codex idle"
        );
        assert!(
            set_key(&mut f, "idle_minutes", "-5").is_err(),
            "negative rejected"
        );
        assert!(
            set_key(&mut f, "bad.key", "1").is_err(),
            "unknown key rejected"
        );
    }
}
