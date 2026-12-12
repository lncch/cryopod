//! `cryopod status [--json]`: one-glance summary of auto-freeze state, pods, and memory.

use std::fmt::Write as _;
use std::time::SystemTime;

use serde::Serialize;

use super::out;
use super::pause::describe;
use super::update;
use crate::config;
use crate::state::{self, PauseState, Pod};

#[derive(Debug, Serialize)]
struct Summary {
    auto_freeze: String,
    paused: bool,
    pods_total: usize,
    awake: usize,
    can_freeze: usize,
    frozen: usize,
    pinned: usize,
    memory_used_mb: i64,
    memory_saved_mb: i64,
    memory_freeable_mb: i64,
    config_path: String,
}

pub(super) fn status(args: &[String]) -> i32 {
    let mut as_json = false;
    for a in args {
        if a.as_str() == "--json" {
            as_json = true;
        } else {
            eprintln!("usage: cryopod status [--json]");
            return 2;
        }
    }
    let pods = match state::list() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("cryopod: {e}");
            return 1;
        }
    };
    let ps = state::pause_state();
    let sum = summarize(
        &pods,
        ps,
        SystemTime::now(),
        &config::config_path().display().to_string(),
    );
    if as_json {
        match serde_json::to_string_pretty(&sum) {
            Ok(s) => out(&format!("{s}\n")),
            Err(e) => {
                eprintln!("cryopod: {e}");
                return 1;
            }
        }
        return 0;
    }
    out(&render(&sum));
    if let Some(line) = update::notice() {
        eprintln!("{line}");
    }
    0
}

fn summarize(pods: &[Pod], ps: PauseState, now: SystemTime, cfg_path: &str) -> Summary {
    let (mut awake, mut can_freeze, mut frozen, mut pinned) = (0, 0, 0, 0);
    let (mut used, mut saved, mut freeable) = (0_i64, 0_i64, 0_i64);
    for p in pods {
        if p.pinned {
            pinned += 1;
        }
        if p.state == "frozen" {
            frozen += 1;
            saved += p.mb;
        } else {
            awake += 1;
            used += p.mb;
            if p.why_awake.is_empty() && p.idle_since.is_some() && !p.pinned {
                can_freeze += 1;
                freeable += p.mb;
            }
        }
    }
    Summary {
        auto_freeze: describe(ps, now),
        paused: ps.is_paused(),
        pods_total: pods.len(),
        awake,
        can_freeze,
        frozen,
        pinned,
        memory_used_mb: used,
        memory_saved_mb: saved,
        memory_freeable_mb: freeable,
        config_path: cfg_path.to_owned(),
    }
}

fn render(s: &Summary) -> String {
    let mut buf = String::new();
    let _ = writeln!(buf, "Auto-freeze : {}", s.auto_freeze);
    let _ = writeln!(
        buf,
        "Pods        : {} total ({} awake, {} can freeze, {} frozen, {} pinned)",
        s.pods_total, s.awake, s.can_freeze, s.frozen, s.pinned
    );
    let _ = writeln!(
        buf,
        "Memory      : {} MB awake, {} MB saved by frozen pods ({} MB ready to freeze)",
        s.memory_used_mb, s.memory_saved_mb, s.memory_freeable_mb
    );
    let _ = writeln!(buf, "Config      : {}", s.config_path);
    buf
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::OffsetDateTime;

    #[test]
    fn summarize_counts_pods_and_memory() {
        let now = SystemTime::now();
        let t = Some(OffsetDateTime::from(now));
        let pods = vec![
            Pod {
                id: 1,
                state: "frozen".into(),
                mb: 250,
                ..Pod::default()
            },
            Pod {
                id: 2,
                state: "awake".into(),
                mb: 200,
                idle_since: t,
                ..Pod::default()
            },
            Pod {
                id: 3,
                state: "awake".into(),
                mb: 150,
                pinned: true,
                why_awake: "pinned by user".into(),
                idle_since: t,
                ..Pod::default()
            },
        ];
        let s = summarize(&pods, PauseState::PausedIndefinitely, now, "/tmp/c.toml");
        assert!(s.paused, "paused flag");
        assert_eq!(s.pods_total, 3, "total");
        assert_eq!(s.frozen, 1, "frozen");
        assert_eq!(s.awake, 2, "awake");
        assert_eq!(s.can_freeze, 1, "can freeze");
        assert_eq!(s.pinned, 1, "pinned");
        assert_eq!(s.memory_saved_mb, 250, "saved");
        assert_eq!(s.memory_used_mb, 350, "used");
        assert_eq!(s.memory_freeable_mb, 200, "freeable");
        assert!(render(&s).contains("250 MB saved"), "rendered saved");
    }
}
