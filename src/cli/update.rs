//! The update notice: once a day a detached `cryopod __update-check` asks GitHub for the newest
//! release. `list` and `status` then print one line on stderr when a newer one exists.

use std::env;
use std::fs;
use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::VERSION;
use crate::state;

const RELEASES_URL: &str = "https://github.com/lncch/cryopod/releases/latest";
const DAY_SECS: u64 = 86_400;
/// Windows: no console window for the detached check (`CREATE_NO_WINDOW`).
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The cache file: when the last check ran (`None`: never) and the newest version it found.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Cache {
    checked: Option<u64>,
    latest: String,
}

/// The line `list` and `status` print to stderr, or `None` when there is nothing to say. Also
/// starts a background check when the cache is a day old or more.
pub(super) fn notice() -> Option<String> {
    let off = env::var_os("CRYOPOD_NO_UPDATE_CHECK").is_some_and(|v| !v.is_empty());
    if off || !io::stderr().is_terminal() {
        return None;
    }
    let now = now_secs();
    let cache = read_cache();
    if due(cache.checked, now) {
        // Written first, so parallel runs do not each start a check.
        write_cache(&Cache {
            checked: Some(now),
            latest: cache.latest.clone(),
        });
        spawn_check();
    }
    if !is_newer(&cache.latest, VERSION) {
        return None;
    }
    let exe = env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    Some(format!(
        "cryopod {} is out (you have {VERSION}). Update: {}",
        cache.latest,
        install_hint(&exe)
    ))
}

/// `cryopod __update-check` (hidden): asks GitHub for the newest tag and caches it. A failure
/// writes nothing and is not an error.
pub(super) fn check(_args: &[String]) -> i32 {
    if let Some(latest) = fetch_latest() {
        write_cache(&Cache {
            checked: Some(now_secs()),
            latest,
        });
    }
    0
}

/// Starts `cryopod __update-check` detached; the caller does not wait for it.
fn spawn_check() {
    let Ok(exe) = env::current_exe() else {
        return;
    };
    let mut cmd = Command::new(exe);
    cmd.arg("__update-check")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let _ = cmd.spawn();
}

/// Asks GitHub for the release redirect's headers with curl; `None` on any failure.
fn fetch_latest() -> Option<String> {
    let out = Command::new("curl")
        .args(["-fsSI", "--max-time", "10", RELEASES_URL])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_location(&String::from_utf8_lossy(&out.stdout))
}

/// The tag in the `location:` header of a release redirect, without its `v`: `.../tag/v0.7.2`
/// gives `0.7.2`.
fn parse_location(headers: &str) -> Option<String> {
    let loc = headers.lines().find_map(|l| {
        let (name, value) = l.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("location")
            .then_some(value.trim())
    })?;
    let (_, tag) = loc.rsplit_once("/tag/")?;
    let tag = tag.strip_prefix('v').unwrap_or(tag);
    (!tag.is_empty()).then(|| tag.to_owned())
}

/// True when `latest` is a dotted number above `current`. Anything that does not parse is not
/// newer.
fn is_newer(latest: &str, current: &str) -> bool {
    match (dotted(latest), dotted(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

/// `1.2.3` as numbers; `None` if any part is not a number.
fn dotted(v: &str) -> Option<Vec<u64>> {
    v.split('.').map(|p| p.parse::<u64>().ok()).collect()
}

/// The update command for a binary at `exe_path`: Homebrew, Scoop, winget, cargo, or the release page.
fn install_hint(exe_path: &str) -> &'static str {
    let p = exe_path.to_lowercase().replace('\\', "/");
    if p.contains("/cellar/") || p.contains("/homebrew/") || p.contains("/linuxbrew/") {
        "brew upgrade cryopod"
    } else if p.contains("/scoop/") {
        "scoop update cryopod"
    } else if p.contains("/winget/") {
        "winget upgrade lncch.cryopod"
    } else if p.contains("/.cargo/bin/") {
        "cargo install cryopod"
    } else {
        RELEASES_URL
    }
}

/// True when nothing was checked, or the last check is a day old or more (either way round).
fn due(checked: Option<u64>, now: u64) -> bool {
    checked.is_none_or(|c| now.abs_diff(c) >= DAY_SECS)
}

/// The cache file's contents; a missing or unreadable file is an empty cache.
fn read_cache() -> Cache {
    fs::read(cache_file())
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Writes the cache file; errors are ignored, the notice is optional.
fn write_cache(c: &Cache) {
    let _ = fs::create_dir_all(state::state_dir());
    if let Ok(json) = serde_json::to_vec(c) {
        let _ = fs::write(cache_file(), json);
    }
}

fn cache_file() -> PathBuf {
    state::state_dir().join("update-check.json")
}

/// Seconds since the Unix epoch; a clock before 1970 counts as 0.
fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newer_compares_numbers_not_text() {
        assert!(is_newer("0.7.10", "0.7.9"), "10 beats 9");
        assert!(!is_newer("0.7.9", "0.7.10"), "9 is older");
        assert!(!is_newer("0.7.1", "0.7.1"), "equal is not newer");
        assert!(!is_newer("garbage", "0.7.1"), "unparsed is not newer");
        assert!(!is_newer("", "0.7.1"), "empty cache is not newer");
        assert!(!is_newer("0.8.0-beta", "0.7.1"), "suffix is not a number");
    }

    #[test]
    fn location_header_gives_the_tag_without_v() {
        let crlf =
            "HTTP/2 302\r\nlocation: https://github.com/lncch/cryopod/releases/tag/v0.7.10\r\n\r\n";
        assert_eq!(
            parse_location(crlf),
            Some("0.7.10".into()),
            "lowercase, CRLF"
        );
        let cap = "HTTP/1.1 302 Found\r\nLocation: https://github.com/lncch/cryopod/releases/tag/0.8.0\r\n";
        assert_eq!(
            parse_location(cap),
            Some("0.8.0".into()),
            "capitalised, no v"
        );
        assert_eq!(parse_location("HTTP/2 200\r\n"), None, "no location");
        assert_eq!(
            parse_location("location: https://example.com/x\n"),
            None,
            "no tag"
        );
    }

    #[test]
    fn install_hint_follows_the_install_path() {
        assert_eq!(
            install_hint("/opt/homebrew/Cellar/cryopod/0.7.1/bin/cryopod"),
            "brew upgrade cryopod"
        );
        assert_eq!(install_hint("/usr/local/bin/cryopod"), RELEASES_URL);
        assert_eq!(
            install_hint("/Users/x/.cargo/bin/cryopod"),
            "cargo install cryopod"
        );
        assert_eq!(
            install_hint(r"C:\Users\x\AppData\Local\Microsoft\WinGet\Links\cryopod.exe"),
            "winget upgrade lncch.cryopod"
        );
        assert_eq!(
            install_hint(r"C:\Users\x\scoop\apps\cryopod\current\cryopod.exe"),
            "scoop update cryopod"
        );
    }

    #[test]
    fn check_is_due_when_never_run_or_a_day_old() {
        let now = 1_000_000;
        assert!(due(None, now), "never checked");
        assert!(!due(Some(now - DAY_SECS + 1), now), "23 h 59 min old");
        assert!(due(Some(now - DAY_SECS), now), "exactly a day old");
        assert!(due(Some(now + DAY_SECS), now), "dated in the future");
    }
}
