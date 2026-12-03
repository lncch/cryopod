//! `cryopod pause [--for 2h]` and `cryopod resume`: toggle auto-freeze globally without uninstalling.

use std::time::{Duration, SystemTime};

use super::{out, parse_duration};
use crate::pod::safety::ago;
use crate::state::{self, PauseState};

pub(super) fn pause(args: &[String]) -> i32 {
    let mut for_dur: Option<Duration> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a.as_str() == "--for" {
            let Some(v) = it.next() else {
                eprintln!("cryopod: --for needs a duration (30m, 2h, 1d)");
                return 2;
            };
            match parse_duration(v) {
                Ok(d) if !d.is_zero() => for_dur = Some(d),
                Ok(_) => {
                    eprintln!("cryopod: --for duration must be greater than zero");
                    return 2;
                }
                Err(e) => {
                    eprintln!("cryopod: {e}");
                    return 2;
                }
            }
        } else {
            eprintln!("usage: cryopod pause [--for 2h]");
            return 2;
        }
    }
    let until = for_dur.map(|d| SystemTime::now() + d);
    if let Err(e) = state::pause(until) {
        eprintln!("cryopod: {e}");
        return 1;
    }
    match for_dur {
        Some(d) => out(&format!(
            "Auto-freeze paused for {} (manual `cryopod freeze` still works).\n",
            ago(d)
        )),
        None => out(
            "Auto-freeze paused until `cryopod resume` (manual `cryopod freeze` still works).\n",
        ),
    }
    0
}

pub(super) fn resume(args: &[String]) -> i32 {
    if !args.is_empty() {
        eprintln!("usage: cryopod resume");
        return 2;
    }
    let was_paused = state::is_paused();
    if let Err(e) = state::resume() {
        eprintln!("cryopod: {e}");
        return 1;
    }
    if was_paused {
        out("Auto-freeze resumed.\n");
    } else {
        out("Auto-freeze is already active.\n");
    }
    0
}

/// Short human description of `ps` relative to `now`.
pub(super) fn describe(ps: PauseState, now: SystemTime) -> String {
    match ps {
        PauseState::Active => "active".into(),
        PauseState::PausedIndefinitely => "paused (until `cryopod resume`)".into(),
        PauseState::PausedUntil(t) => {
            let left = t.duration_since(now).unwrap_or_default();
            format!("paused ({} left)", ago(left))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn pause_rejects_bad_args() {
        assert_eq!(pause(&args(&["--for"])), 2, "missing duration");
        assert_eq!(pause(&args(&["--for", "0m"])), 2, "zero duration");
        assert_eq!(pause(&args(&["--bogus"])), 2, "unknown flag");
    }

    #[test]
    fn resume_rejects_extra_args() {
        assert_eq!(resume(&args(&["--all"])), 2, "unexpected flag");
    }

    #[test]
    fn describe_formats_pause_states() {
        let now = SystemTime::now();
        assert_eq!(describe(PauseState::Active, now), "active", "active");
        assert!(
            describe(PauseState::PausedIndefinitely, now).contains("paused"),
            "indefinite"
        );
        let later = now + Duration::from_secs(7200);
        assert!(
            describe(PauseState::PausedUntil(later), now).contains("2 h"),
            "timed pause"
        );
    }
}
