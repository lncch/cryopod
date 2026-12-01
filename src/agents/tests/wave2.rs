//! The v0.5.0 adapters (crush, copilot, cursor-agent, goose, droid, auggie, openhands), against
//! sample stores in temp dirs. No test runs a real agent: flag tables are built in or preset.

use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use rusqlite::Connection;
use serde_json::json;
use time::OffsetDateTime;

use super::super::{is_uuid, names, new, rivals, Agent, FindError, Info, PodView, Rival};
use super::{now, pod, strings, write};
use crate::testutil::{env_lock, TempDir};

const MIN: Duration = Duration::from_secs(60);

fn ambiguous(r: &Result<Option<Info>, FindError>) -> bool {
    matches!(r, Err(FindError::Ambiguous(_)))
}

// ---- shared ----

/// A crush or auggie pod keeps its sessions per project, not per folder: pods in two folders of
/// one project share a store, so each is the other's rival. A pod run with a flag that moves
/// its store or folder elsewhere counts in every folder.
#[test]
fn rivals_share_a_project_store() {
    let root = TempDir::new();
    let r = root.path().to_string_lossy().into_owned();
    for d in [
        "repo/.crush",
        "repo/.git",
        "repo/a/deep",
        "repo/b",
        "other/.crush",
    ] {
        fs::create_dir_all(root.path().join(d)).unwrap();
    }
    let pod = |id, agent: &str, cwd: &str, args: &[&str]| crate::state::Pod {
        id,
        agent: agent.into(),
        cwd: format!("{r}/{cwd}"),
        args: strings(args),
        started: Some(now().into()),
        ..crate::state::Pod::default()
    };
    let ids = |pods: &[crate::state::Pod], agent: &str, cwd: &str| -> Vec<i32> {
        rivals(pods, agent, &format!("{r}/{cwd}"), 1)
            .iter()
            .map(|x| x.id)
            .collect()
    };
    let crush = [
        pod(1, "crush", "repo/a/deep", &[]),
        pod(2, "crush", "repo/b", &[]),
        pod(3, "crush", "other", &[]),
        pod(4, "crush", "other", &["-D", "/x"]),
        pod(5, "crush", "other", &["--cwd=/y"]),
        pod(6, "goose", "repo/b", &[]),
    ];
    assert_eq!(ids(&crush, "crush", "repo/a/deep"), [2, 4, 5]);
    assert_eq!(ids(&crush, "crush", "other"), [3, 4, 5]);
    let auggie = [
        pod(1, "auggie", "repo/a", &[]),
        pod(2, "auggie", "repo/b", &[]),
        pod(3, "auggie", "other", &[]),
        pod(4, "auggie", "other", &["-w", "/x"]),
    ];
    assert_eq!(ids(&auggie, "auggie", "repo/a"), [2, 4]);
    let cursor = [
        pod(2, "cursor-agent", "repo/b", &[]),
        pod(3, "cursor-agent", "repo/a", &[]),
        pod(4, "cursor-agent", "other", &["--workspace", "/x"]),
        pod(5, "cursor-agent", "other", &["-w"]),
    ];
    assert_eq!(ids(&cursor, "cursor-agent", "repo/a"), [3, 4, 5]);
    // goose keeps one store but files each chat under its folder: the folder decides
    let goose = [
        pod(2, "goose", "repo/b", &[]),
        pod(3, "goose", "repo/a", &[]),
    ];
    assert_eq!(ids(&goose, "goose", "repo/a"), [3]);
}

