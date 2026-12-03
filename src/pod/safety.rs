//! The safety check: whether a freeze may happen, and the reason shown when it may not.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::agents::Info;

/// Whether the caller overrides the idle and busy checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Force {
    Yes,
    #[default]
    No,
}

/// Whether the user pinned this pod via `cryopod pin`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum UserPin {
    Yes,
    #[default]
    No,
}

#[derive(Debug)]
pub(crate) struct Input {
    pub(crate) info: Option<Info>,
    /// Why the session id lookup failed (the error's text).
    pub(crate) find_err: Option<String>,
    pub(crate) unsent: bool,
    pub(crate) last_key: Option<SystemTime>,
    pub(crate) last_output: Option<SystemTime>,
    /// When the current agent run started (pod start or thaw): opening a chat is use.
    pub(crate) started: Option<SystemTime>,
    pub(crate) idle_for: Duration,
    pub(crate) busy_shells: usize,
    pub(crate) agent_children: usize,
    pub(crate) caller_is_descendant: bool,
    /// A /loop or /schedule line was sent in this pod.
    pub(crate) loop_pinned: bool,
    pub(crate) user_pinned: UserPin,
    pub(crate) force: Force,
    pub(crate) now: SystemTime,
}

#[cfg(test)]
impl Default for Input {
    fn default() -> Input {
        Input {
            info: None,
            find_err: None,
            unsent: false,
            last_key: None,
            last_output: None,
            started: None,
            idle_for: Duration::ZERO,
            busy_shells: 0,
            agent_children: 0,
            caller_is_descendant: false,
            loop_pinned: false,
            user_pinned: UserPin::No,
            force: Force::No,
            now: UNIX_EPOCH,
        }
    }
}

/// When the pod was last used. With a known busy flag, output does not count:
/// a spinner or clock redraw is not use. Starting the agent run counts, so a resumed old chat
/// is not idle since its transcript's last write. No time at all gives the epoch.
pub(crate) fn idle_ref(input: &Input) -> SystemTime {
    let active = input.info.as_ref().and_then(|i| i.active);
    let known = input.info.as_ref().is_some_and(|i| i.busy_known);
    let output = if known { None } else { input.last_output };
    [input.last_key, output, active, input.started]
        .into_iter()
        .flatten()
        .max()
        .unwrap_or(UNIX_EPOCH)
}

/// Returns why the pod must stay awake, or `None` when it may freeze.
/// `Force::Yes` skips only the busy and idle checks.
pub(crate) fn check(input: &Input) -> Option<String> {
    if let Some(e) = &input.find_err {
        return Some(format!("session id: {e}"));
    }
    let Some(info) = &input.info else {
        return Some("session id: not found".into());
    };
    if input.caller_is_descendant {
        return Some("this is the session running cryopod".into());
    }
    if input.unsent {
        return Some("unsent typed text".into());
    }
    if input.busy_shells > 0 {
        return Some(format!(
            "{} background command(s) still running",
            input.busy_shells
        ));
    }
    if input.agent_children > 0 {
        return Some(format!(
            "{} subagent(s) still running",
            input.agent_children
        ));
    }
    if info.pinned {
        return Some(if info.pinned_why.is_empty() {
            "the agent holds something a freeze would break".into()
        } else {
            info.pinned_why.clone()
        });
    }
    if input.loop_pinned {
        return Some("a /loop or scheduled task may be pending".into());
    }
    if input.force == Force::Yes {
        return None;
    }
    if input.user_pinned == UserPin::Yes {
        return Some("pinned by user".into());
    }
    if info.busy_known && info.busy {
        return Some("the agent is busy".into());
    }
    // A reference in the future refuses, even with idle_for zero (Go's negative idle did); the
    // text shows it as 0 s.
    match input.now.duration_since(idle_ref(input)) {
        Ok(idle) if idle >= input.idle_for => None,
        Ok(idle) => Some(format!("used {} ago", ago(idle))),
        Err(_) => Some(format!("used {} ago", ago(Duration::ZERO))),
    }
}

/// Formats a duration the way list and refusals show it.
pub(crate) fn ago(d: Duration) -> String {
    let secs = d.as_secs();
    if secs < 60 {
        format!("{secs} s")
    } else if secs < 3600 {
        format!("{} min", secs / 60)
    } else {
        format!("{} h {} min", secs / 3600, secs % 3600 / 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::Info;

    const MIN: Duration = Duration::from_secs(60);

    fn info() -> Info {
        Info {
            sid: "s".into(),
            busy_known: true,
            busy: true,
            active: Some(SystemTime::now() - 60 * MIN),
            pinned: true,
            pinned_why: "Remote Control is on".into(),
            ..Info::default()
        }
    }

    type Step = (&'static str, fn(&mut Input));

    fn steps() -> Vec<Step> {
        vec![
            ("session id: ambiguous: 2 sessions", |i| {
                i.find_err = None;
            }),
            ("session id: not found", |i| {
                i.info = Some(info());
            }),
            ("this is the session running cryopod", |i| {
                i.caller_is_descendant = false;
            }),
            ("unsent typed text", |i| {
                i.unsent = false;
            }),
            ("2 background command(s) still running", |i| {
                i.busy_shells = 0;
            }),
            ("1 subagent(s) still running", |i| {
                i.agent_children = 0;
            }),
            ("Remote Control is on", |i| {
                if let Some(x) = i.info.as_mut() {
                    x.pinned = false;
                }
            }),
            ("a /loop or scheduled task may be pending", |i| {
                i.loop_pinned = false;
            }),
            ("the agent is busy", |i| {
                if let Some(x) = i.info.as_mut() {
                    x.busy = false;
                }
            }),
            ("used 2 min ago", |i| {
                i.last_key = Some(i.now - 60 * MIN);
            }),
        ]
    }

    /// Fails every check; each step fixes one more, so the order is tested too.
    fn bad(now: SystemTime) -> Input {
        Input {
            find_err: Some("ambiguous: 2 sessions".into()),
            info: None,
            caller_is_descendant: true,
            unsent: true,
            busy_shells: 2,
            agent_children: 1,
            loop_pinned: true,
            last_key: Some(now - 2 * MIN),
            idle_for: 20 * MIN,
            now,
            ..Input::default()
        }
    }

    #[test]
    fn check_order() {
        let mut input = bad(SystemTime::now());
        for (i, (want, fix)) in steps().iter().enumerate() {
            assert_eq!(check(&input).as_deref(), Some(*want), "step {i}");
            fix(&mut input);
        }
        assert_eq!(check(&input), None, "after every fix");
    }

    #[test]
    fn force_skips_busy_and_idle_only() {
        let all = steps();
        for i in 0..8 {
            let mut input = bad(SystemTime::now());
            for (_, fix) in &all[..i] {
                fix(&mut input);
            }
            input.force = Force::Yes;
            assert_eq!(check(&input).as_deref(), Some(all[i].0), "force step {i}");
        }
        let now = SystemTime::now();
        let mut x = info();
        x.pinned = false;
        let input = Input {
            info: Some(x),
            last_key: Some(now - 2 * MIN),
            idle_for: 20 * MIN,
            now,
            force: Force::Yes,
            ..Input::default()
        };
        assert_eq!(check(&input), None, "force with busy and recent key");
    }

    #[test]
    fn pinned_without_reason_still_refuses() {
        let input = Input {
            info: Some(Info {
                sid: "s".into(),
                pinned: true,
                ..Info::default()
            }),
            now: SystemTime::now(),
            force: Force::Yes,
            ..Input::default()
        };
        assert_eq!(
            check(&input).as_deref(),
            Some("the agent holds something a freeze would break")
        );
    }

    #[test]
    fn known_busy_flag_ignores_output() {
        let now = SystemTime::now();
        let idle = now - 31 * MIN;
        let mut input = Input {
            info: Some(Info {
                sid: "s".into(),
                busy_known: true,
                active: Some(idle),
                ..Info::default()
            }),
            last_key: Some(idle),
            last_output: Some(now),
            idle_for: 30 * MIN,
            now,
            ..Input::default()
        };
        assert_eq!(check(&input), None, "busy known, output now");
        if let Some(x) = input.info.as_mut() {
            x.busy_known = false;
        }
        assert_eq!(check(&input).as_deref(), Some("used 0 s ago"));
    }

    #[test]
    fn recent_transcript_counts() {
        let now = SystemTime::now();
        let input = Input {
            info: Some(Info {
                sid: "s".into(),
                busy_known: true,
                active: Some(now - 5 * MIN),
                ..Info::default()
            }),
            last_key: Some(now - 31 * MIN),
            idle_for: 30 * MIN,
            now,
            ..Input::default()
        };
        assert_eq!(check(&input).as_deref(), Some("used 5 min ago"));
    }

    /// A last use after `now` (clock skew) refuses even when `idle_for` is zero, as in Go.
    #[test]
    fn future_last_use_refuses_even_with_zero_idle_for() {
        let now = SystemTime::now();
        let input = Input {
            info: Some(Info {
                sid: "s".into(),
                ..Info::default()
            }),
            last_key: Some(now + MIN),
            idle_for: Duration::ZERO,
            now,
            ..Input::default()
        };
        assert_eq!(check(&input).as_deref(), Some("used 0 s ago"));
    }

    /// Opening an old chat (`claude --resume`, `-c`) is use: idle time counts from the agent
    /// run's start, not from the transcript's last write hours ago.
    #[test]
    fn a_fresh_run_counts_as_use() {
        let now = SystemTime::now();
        let input = Input {
            info: Some(Info {
                sid: "s".into(),
                busy_known: true,
                active: Some(now - 120 * MIN),
                ..Info::default()
            }),
            started: Some(now - MIN),
            idle_for: 30 * MIN,
            now,
            ..Input::default()
        };
        assert_eq!(check(&input).as_deref(), Some("used 1 min ago"));
    }

    #[test]
    fn idle_ref_without_any_time_is_the_epoch() {
        assert_eq!(idle_ref(&Input::default()), UNIX_EPOCH);
    }

    /// Every refusal text, spelled out: a change to one must change this list too.
    #[test]
    fn reason_strings_are_frozen() {
        let now = SystemTime::now();
        let base = || Input {
            info: Some(Info::default()),
            idle_for: 20 * MIN,
            last_key: Some(now),
            now,
            ..Input::default()
        };
        let cases: Vec<(&str, Input)> = vec![
            (
                "session id: store gone",
                Input {
                    find_err: Some("store gone".into()),
                    ..base()
                },
            ),
            (
                "session id: not found",
                Input {
                    info: None,
                    ..base()
                },
            ),
            (
                "this is the session running cryopod",
                Input {
                    caller_is_descendant: true,
                    ..base()
                },
            ),
            (
                "unsent typed text",
                Input {
                    unsent: true,
                    ..base()
                },
            ),
            (
                "3 background command(s) still running",
                Input {
                    busy_shells: 3,
                    ..base()
                },
            ),
            (
                "4 subagent(s) still running",
                Input {
                    agent_children: 4,
                    ..base()
                },
            ),
            (
                "the agent holds something a freeze would break",
                Input {
                    info: Some(Info {
                        pinned: true,
                        ..Info::default()
                    }),
                    ..base()
                },
            ),
            (
                "why text",
                Input {
                    info: Some(Info {
                        pinned: true,
                        pinned_why: "why text".into(),
                        ..Info::default()
                    }),
                    ..base()
                },
            ),
            (
                "a /loop or scheduled task may be pending",
                Input {
                    loop_pinned: true,
                    ..base()
                },
            ),
            (
                "the agent is busy",
                Input {
                    info: Some(Info {
                        busy_known: true,
                        busy: true,
                        ..Info::default()
                    }),
                    ..base()
                },
            ),
            ("used 0 s ago", base()),
        ];
        for (want, input) in cases {
            assert_eq!(check(&input).as_deref(), Some(want));
        }
    }

    #[test]
    fn ago_formats() {
        for (d, want) in [
            (Duration::from_secs(12), "12 s"),
            (3 * MIN, "3 min"),
            (125 * MIN, "2 h 5 min"),
        ] {
            assert_eq!(ago(d), want);
        }
    }
}
