//! `cryopod list` and `list --json` against the Go v0.2.1 goldens in tests/golden, over pod files
//! built the way tests/golden/tools.py `mkstate` builds them.

use std::fs;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Child;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

#[cfg(unix)]
use serde_json::{json, Value};
#[cfg(unix)]
use time::format_description::well_known::Rfc3339;
#[cfg(unix)]
use time::{Duration, OffsetDateTime};

const BIN: &str = env!("CARGO_BIN_EXE_cryopod");

fn repo() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "list{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("home")).expect("create scratch");
    dir
}

/// Five live stand-in pids (`sleep`), killed and reaped on drop.
#[cfg(unix)]
struct Sleepers(Vec<Child>);

#[cfg(unix)]
impl Sleepers {
    fn new() -> Self {
        Sleepers(
            (0..5)
                .map(|_| {
                    Command::new("sleep")
                        .arg("600")
                        .stdin(Stdio::null())
                        .spawn()
                        .expect("spawn sleep")
                })
                .collect(),
        )
    }

    /// Pids in the order `list` reads their files: by file name, so as text.
    fn sorted(&self) -> Vec<String> {
        let mut p: Vec<String> = self.0.iter().map(|c| c.id().to_string()).collect();
        p.sort();
        p
    }
}

#[cfg(unix)]
impl Drop for Sleepers {
    fn drop(&mut self) {
        for c in &mut self.0 {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

#[cfg(unix)]
enum Times {
    Relative,
    Fixed,
}

#[cfg(unix)]
fn iso(t: OffsetDateTime) -> String {
    t.format(&Rfc3339).expect("format time")
}

/// tools.py `mkstate`: the four Go-written fixtures with titles, sizes, times and paths edited.
#[cfg(unix)]
fn mkstate(state: &Path, times: &Times, pids: &[String]) {
    let dir = state.join("pods");
    fs::create_dir_all(&dir).expect("create pods dir");
    let now = OffsetDateTime::now_utc();
    let ago = |secs: f64| match times {
        Times::Relative => iso(now - Duration::seconds_f64(secs)),
        Times::Fixed => "2026-01-01T10:00:00Z".to_owned(),
    };
    let roles = [
        (
            "awake",
            json!({"title": "refactor parser", "mb": 120, "idle_since": ago(630.0)}),
        ),
        (
            "frozen",
            json!({"title": "write docs", "mb": 5, "frozen_at": ago(5430.0), "idle_since": ago(5430.0)}),
        ),
        (
            "awake",
            json!({"title": "a very long title that goes past the forty character cut", "mb": 300,
                   "why_awake": "background command running", "idle_since": ago(90.0)}),
        ),
        (
            "never-frozen-no-args",
            json!({"cwd": "/fixture/work/demo project", "title": "", "mb": 0}),
        ),
        (
            "awake",
            json!({"title": "quick fix", "mb": 80, "idle_since": ago(20.25)}),
        ),
    ];
    for (pid, (name, edits)) in pids.iter().zip(roles) {
        let file = repo().join(format!("tests/fixtures/pods/{name}.json"));
        let mut p: Value =
            serde_json::from_slice(&fs::read(file).expect("read fixture")).expect("parse fixture");
        let common = json!({"bin": "/fixture/bin/claude", "cwd": "/fixture/work", "home": "/fixture/claude"});
        let (common, edits) = (common.as_object(), edits.as_object());
        for (k, v) in common.into_iter().chain(edits).flatten() {
            p[k] = v.clone();
        }
        p["id"] = pid.parse::<i64>().expect("numeric pid").into();
        p["socket"] = format!("/nonexistent/{pid}.sock").into();
        p["child"] = 0.into();
        if matches!(times, Times::Fixed) {
            p["started"] = "2026-01-01T09:00:00Z".into();
        }
        let json = serde_json::to_vec(&p).expect("serialize pod");
        fs::write(dir.join(format!("{pid}.json")), json).expect("write pod file");
    }
}

fn list(dir: &Path, state: &Path, args: &[&str]) -> String {
    let out = Command::new(BIN)
        .arg("list")
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir.join("home"))
        .env("CRYOPOD_STATE", state)
        .stdin(Stdio::null())
        .output()
        .expect("run cryopod list");
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).expect("utf-8 output")
}

/// tools.py `normpids`: pid N (in text order) becomes 1000001.. ; the ID column stays 7 wide.
#[cfg(unix)]
fn normpids(s: &str, pids: &[String]) -> String {
    let mut lines: Vec<String> = s.lines().map(str::to_owned).collect();
    for (i, pid) in pids.iter().enumerate() {
        let new = (1_000_001 + i).to_string();
        for line in &mut lines {
            if line.trim_start().starts_with(&format!("{pid} ")) {
                let end = line.find(pid.as_str()).expect("pid in line") + pid.len();
                *line = format!("{new:>7}{}", &line[end..]);
            }
            *line = line
                .replace(&format!("\"id\": {pid},"), &format!("\"id\": {new},"))
                .replace(&format!("/{pid}.sock"), &format!("/{new}.sock"));
        }
    }
    format!("{}\n", lines.join("\n"))
}

fn golden(name: &str) -> String {
    fs::read_to_string(repo().join("tests/golden").join(name)).expect("read golden")
}

#[test]
fn list_empty_matches_golden() {
    let dir = scratch();
    let state = dir.join("empty");
    assert_eq!(list(&dir, &state, &[]), golden("list_empty.txt"));
    assert_eq!(list(&dir, &state, &["--json"]), golden("list_empty.json"));
}

#[test]
#[cfg(unix)]
fn list_json_matches_golden() {
    let dir = scratch();
    let state = dir.join("s");
    let sleepers = Sleepers::new();
    let pids = sleepers.sorted();
    mkstate(&state, &Times::Fixed, &pids);
    let got = normpids(&list(&dir, &state, &["--json"]), &pids);
    assert_eq!(got, golden("list.json"));
}

#[test]
#[cfg(unix)]
fn list_text_matches_golden() {
    let dir = scratch();
    let state = dir.join("s");
    let sleepers = Sleepers::new();
    let pids = sleepers.sorted();
    mkstate(&state, &Times::Relative, &pids);
    let mut got = normpids(&list(&dir, &state, &[]), &pids);
    // Ruling from Task 1: the "20 s" row is whole seconds of a live clock; check, then mask it.
    let row = got
        .lines()
        .find(|l| l.ends_with("  quick fix"))
        .expect("quick fix row")
        .to_owned();
    let secs: u64 = row[..row.len() - "  quick fix".len()]
        .trim_end()
        .rsplit("  ")
        .next()
        .and_then(|idle| idle.strip_suffix(" s"))
        .and_then(|n| n.trim().parse().ok())
        .unwrap_or_else(|| panic!("idle of {row:?}"));
    assert!((20..=25).contains(&secs), "{row}");
    got = got.replace(&row, &row.replace(&format!("{secs:>2} s"), "20 s"));
    assert_eq!(got, golden("list.txt"));
}
