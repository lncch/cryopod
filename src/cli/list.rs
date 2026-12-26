//! `cryopod list [--json]`: reads pod files only (pods refresh them each tick), so it never
//! waits behind a freeze.

use std::fmt::Write as _;
use std::time::{Duration, SystemTime};

use time::OffsetDateTime;

use super::pause::describe;
use super::{base_name, first_chars, out, update};
use crate::pod::safety::ago;
use crate::state::{self, Pod};

pub(super) fn list(args: &[String]) -> i32 {
    let as_json = match args {
        [] => false,
        [a] if a == "--json" => true,
        _ => {
            eprintln!("usage: cryopod list [--json]");
            return 2;
        }
    };
    let pods = match state::list() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("cryopod: {e}");
            return 1;
        }
    };
    if as_json {
        match serde_json::to_string_pretty(&pods) {
            Ok(s) => out(&format!("{s}\n")),
            Err(e) => {
                eprintln!("cryopod: {e}");
                return 1;
            }
        }
        return 0;
    }
    let now = SystemTime::now();
    out(&render(&pods, now));
    let ps = state::pause_state();
    if ps.is_paused() {
        out(&format!("Auto-freeze is {}.\n", describe(ps, now)));
    }
    if let Some(line) = update::notice() {
        eprintln!("{line}");
    }
    0
}

/// How long ago `t` was. Go's zero time (`None`) is as far back as a Go duration reaches.
fn since(t: Option<OffsetDateTime>, now: SystemTime) -> Duration {
    t.map_or(Duration::from_nanos(i64::MAX.unsigned_abs()), |t| {
        now.duration_since(SystemTime::from(t)).unwrap_or_default()
    })
}

/// The table `list` prints: columns, then the footer.
fn render(pods: &[Pod], now: SystemTime) -> String {
    if pods.is_empty() {
        return "No pods. Start agents with `cryopod run <agent>`.\n".into();
    }
    let mut s = format!(
        "{:>7}  {:<8} {:<10} {:>7}  {:>11}  {}\n",
        "ID", "AGENT", "STATE", "MEMORY", "IDLE", "TITLE / FOLDER"
    );
    let mut total = 0;
    for p in pods {
        let (mut st, mut idle, mut note, mut mb) = ("awake", "?".to_owned(), String::new(), p.mb);
        let title = if p.title.is_empty() {
            base_name(&p.cwd)
        } else {
            &p.title
        };
        if p.state == "frozen" {
            (st, mb, idle) = ("frozen", 0, ago(since(p.frozen_at, now)));
        } else if p.pinned {
            note = if p.why_awake.is_empty() {
                "   (pinned by user)".into()
            } else {
                format!("   ({})", p.why_awake)
            };
        } else if p.why_awake.is_empty() && p.idle_since.is_some() {
            st = "can freeze";
            total += mb;
        } else if !p.why_awake.is_empty() {
            note = format!("   ({})", p.why_awake);
        }
        if p.state != "frozen" && p.idle_since.is_some() {
            idle = ago(since(p.idle_since, now));
        }
        let _ = writeln!(
            s,
            "{:>7}  {:<8} {:<10} {:>4} MB  {:>11}  {}{}",
            p.id,
            p.agent,
            st,
            mb,
            idle,
            first_chars(title, 40),
            note
        );
    }
    let _ = writeln!(
        s,
        "\nFreezing every 'can freeze' pod frees about {total} MB."
    );
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pod(id: i32, title: &str, state: &str, idle_secs: u64, now: SystemTime) -> Pod {
        let t = Some(OffsetDateTime::from(now - Duration::from_secs(idle_secs)));
        Pod {
            id,
            agent: "claude".into(),
            cwd: "/work/مشروع".into(),
            title: title.into(),
            state: state.into(),
            mb: 42,
            frozen_at: if state == "frozen" { t } else { None },
            idle_since: t,
            ..Pod::default()
        }
    }

    /// Review Focus 3: widths count characters, as Go's `%-8s` counts runes, and titles are
    /// cut at 40 characters, not bytes.
    #[test]
    fn non_ascii_titles_align_and_cut_by_characters() {
        let now = SystemTime::now();
        let long = "حنش ".repeat(12); // 48 characters, 84 bytes
        let pods = [
            pod(41, "حنش dev", "awake", 90, now),
            pod(1_234_567, &long, "frozen", 7200, now),
            pod(7, "", "awake", 5, now),
        ];
        let want = format!(
            "     ID  AGENT    STATE       MEMORY         IDLE  TITLE / FOLDER\n\
             \x20    41  claude   can freeze   42 MB        1 min  حنش dev\n\
             1234567  claude   frozen        0 MB    2 h 0 min  {}\n\
             \x20     7  claude   can freeze   42 MB          5 s  مشروع\n\
             \n\
             Freezing every 'can freeze' pod frees about 84 MB.\n",
            first_chars(&long, 40)
        );
        assert_eq!(first_chars(&long, 40).chars().count(), 40);
        assert_eq!(render(&pods, now), want);
    }

    #[test]
    fn zero_idle_time_shows_a_question_mark() {
        let now = SystemTime::now();
        let mut p = pod(9, "t", "awake", 0, now);
        p.idle_since = None;
        p.why_awake = "unsent typed text".into();
        assert!(render(&[p], now).contains(
            "      9  claude   awake        42 MB            ?  t   (unsent typed text)\n"
        ));
    }

    #[test]
    fn list_rejects_unknown_flags() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(list(&args(&["--bogus"])), 2, "unknown flag");
        assert_eq!(list(&args(&["--json", "--extra"])), 2, "extra arg");
    }
}
