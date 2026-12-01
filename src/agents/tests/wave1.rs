//! The v0.4.0 adapters (hermes, kimi, grok, qwen, kilo), against sample stores in temp dirs.
//! No test runs a real agent: help text is preset and stores are written here.

use std::path::Path;
use std::time::{Duration, SystemTime};

use serde_json::json;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use super::super::grok::Grok;
use super::super::{Agent, FindError, Info, PodView};
use super::{now, pod, strings, write};
use crate::testutil::TempDir;

const UUID: &str = "123e4567-e89b-12d3-a456-426614174000";
const MIN: Duration = Duration::from_secs(60);

fn rfc3339(t: SystemTime) -> String {
    OffsetDateTime::from(t).format(&Rfc3339).unwrap()
}

fn info(sid: &str) -> Info {
    Info {
        sid: sid.to_owned(),
        ..Info::default()
    }
}

/// A pod whose agent is pid `child` with `home` as the agent's home folder.
fn pod_of(home: &TempDir, child: i32) -> PodView {
    PodView {
        child,
        ..pod(Some(home.path()))
    }
}

fn ambiguous(r: &Result<Option<Info>, FindError>) -> bool {
    matches!(r, Err(FindError::Ambiguous(_)))
}

// ---- grok ----

const GROK_HELP: &str = "Grok Build TUI

Usage: grok [OPTIONS] [PROMPT] [COMMAND]

Arguments:
  [PROMPT]  Initial prompt for the interactive session

Options:
  -v, --version                         Print version
  -m, --model <MODEL>                   Model ID to use
  -p, --single <PROMPT>                 Single-turn prompt
      --prompt-file <PATH>              Single-turn prompt from a file
  -r, --resume [<SESSION_ID_OR_TITLE>]  Resume a session by ID or title
  -c, --continue                        Continue the most recent session
  -s, --session-id <SESSION_ID>         Use a specific session UUID
      --fork-session                    Create a new session ID when resuming

Commands:
  agent  Run the agent
  mcp    Manage MCP servers
";

fn grok() -> Grok {
    let mut g = Grok::new(Path::new(""), Path::new(""));
    g.0.set_help(GROK_HELP, "grok");
    g
}

fn grok_entries(home: &TempDir, entries: &serde_json::Value) {
    write(
        home.path().join("active_sessions.json"),
        &entries.to_string(),
    );
}

fn grok_summary(home: &TempDir, sid: &str, title: &str) {
    write(
        home.path().join(format!("sessions/%2Fw/{sid}/summary.json")),
        &json!({"session_summary": title, "created_at": rfc3339(now()), "updated_at": rfc3339(now() + MIN), "num_messages": 2})
            .to_string(),
    );
}

#[test]
fn grok_args() {
    let g = grok();
    for args in [&[][..], &["fix it"], &["-m", "x"], &["-r", UUID]] {
        assert!(g.interactive(&strings(args)), "{args:?}");
    }
    for args in [
        &["-p", "hi"][..],
        &["--single=hi"],
        &["--print", "hi"],
        &["--prompt-file", "x"],
        &["--prompt-json", "[]"],
        &["mcp", "list"],
        &["-v"],
    ] {
        assert!(!g.interactive(&strings(args)), "{args:?}");
    }
    for (args, want) in [
        (&["-r", UUID][..], Some(UUID)),
        (
            &["--resume=123e4567-e89b-12d3-a456-426614174000"],
            Some(UUID),
        ),
        (&["--load", UUID], Some(UUID)),
        (&["-s", UUID], Some(UUID)),
        (&["-r", "my title"], None),
        (&["-r"], None),
        (&["-c"], None),
    ] {
        assert_eq!(g.recorded_id(&strings(args)).as_deref(), want, "{args:?}");
    }
    for (args, want) in [
        (&["-r"][..], true),
        (&["--resume", "my title"], true),
        (&["-c"], true),
        (&["--continue"], true),
        (&["-r", UUID], false),
        (&["-s", UUID], false),
        (&[], false),
    ] {
        assert_eq!(g.resumes_unnamed(&strings(args)), want, "{args:?}");
    }
}

#[test]
fn grok_finds_the_session_by_pid() {
    let home = TempDir::new();
    let opened = rfc3339(now() + Duration::from_secs(1));
    grok_entries(
        &home,
        &json!([
            {"session_id": "s-other", "pid": 99, "cwd": "/w", "opened_at": opened},
            {"session_id": "s-1", "pid": 4242, "cwd": "/w", "opened_at": opened},
        ]),
    );
    grok_summary(&home, "s-1", "fix the bug");
    let got = grok().find(&pod_of(&home, 4242)).unwrap().unwrap();
    assert_eq!(
        (got.sid.as_str(), got.title.as_str()),
        ("s-1", "fix the bug")
    );
    assert!(
        !got.empty && !got.busy_known && got.active.is_some(),
        "{got:?}"
    );
    // the TUI may run under a wrapper: a pid in the child's tree counts too
    let mut p = pod_of(&home, 1);
    p.child_tree = vec![7, 4242];
    assert_eq!(grok().find(&p).unwrap().unwrap().sid, "s-1");
}

#[test]
fn grok_refuses_what_it_cannot_prove() {
    let home = TempDir::new();
    let g = grok();
    // no registry (or a community grok-cli that writes none): nothing
    assert!(g.find(&pod_of(&home, 4242)).unwrap().is_none());
    // an entry written before this pod started is a recycled pid's, not this pod's
    grok_entries(
        &home,
        &json!([{"session_id": "s-old", "pid": 4242, "cwd": "/w", "opened_at": rfc3339(now() - MIN)}]),
    );
    assert!(g.find(&pod_of(&home, 4242)).unwrap().is_none());
    // two sessions for this pod's process: refuse
    let opened = rfc3339(now() + Duration::from_secs(1));
    grok_entries(
        &home,
        &json!([
            {"session_id": "s-1", "pid": 4242, "cwd": "/w", "opened_at": opened},
            {"session_id": "s-2", "pid": 4242, "cwd": "/w", "opened_at": opened},
        ]),
    );
    assert!(ambiguous(&g.find(&pod_of(&home, 4242))));
    // a session with no summary yet has nothing to resume
    grok_entries(
        &home,
        &json!([{"session_id": "s-3", "pid": 4242, "cwd": "/w", "opened_at": opened}]),
    );
    let got = g.find(&pod_of(&home, 4242)).unwrap().unwrap();
    assert!(got.sid == "s-3" && got.empty, "{got:?}");
    // a broken registry is no registry
    write(home.path().join("active_sessions.json"), "{not json");
    assert!(g.find(&pod_of(&home, 4242)).unwrap().is_none());
}

#[test]
fn grok_resume_argv() {
    let g = grok();
    let args = strings(&[
        "--model",
        "x",
        "fix it",
        "-r",
        UUID,
        "--fork-session",
        "-s",
        UUID,
        "-p",
        "hi",
    ]);
    assert_eq!(
        g.resume_argv("grok", &args, &info("SID")),
        ["grok", "--model", "x", "--resume", "SID"]
    );
    let empty = Info {
        empty: true,
        ..info("SID")
    };
    assert_eq!(
        g.resume_argv("grok", &strings(&["-c", "-m", "x"]), &empty),
        ["grok", "-m", "x"]
    );
}
