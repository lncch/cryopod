//! `alias`, `setup` and `adopt` against the Go v0.2.1 goldens in tests/golden. The capture is
//! tests/golden/capture.sh itself, run against the Rust binary: it builds the same isolated
//! environment (env -i, fake herdr and tmux from tests/golden/fixtures, detached stand-in
//! agents) and applies the mask rules of tests/golden/README.md while writing its output.
//! Needs `bash`, `go`, `python3` and `lsof` on PATH (checked first); `CRYOPOD_SKIP_GO=1` skips
//! these tests when only `go` is missing.
#![cfg(unix)]

use std::collections::HashMap;
use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

const BIN: &str = env!("CARGO_BIN_EXE_cryopod");

fn golden() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

fn on_path(tool: &str) -> bool {
    env::var_os("PATH").is_some_and(|p| {
        env::split_paths(&p).any(|d| {
            fs::metadata(d.join(tool))
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
    })
}

/// What capture.sh wrote, read into memory, and the folder if it was kept (some file differs).
struct Capture {
    files: HashMap<&'static str, Vec<u8>>,
    kept: Option<PathBuf>,
}

/// Runs capture.sh once for all tests. `None`: Go is missing and `CRYOPOD_SKIP_GO=1` says skip.
/// The capture folder is removed when every file matches its golden, else kept and printed.
fn captured() -> Option<&'static Capture> {
    static OUT: OnceLock<Option<Capture>> = OnceLock::new();
    OUT.get_or_init(|| {
        let missing: Vec<&str> = ["bash", "go", "python3", "lsof"]
            .into_iter()
            .filter(|t| !on_path(t))
            .collect();
        if missing == ["go"] && env::var_os("CRYOPOD_SKIP_GO").is_some_and(|v| v == "1") {
            eprintln!("SKIPPED shell goldens: `go` is not on PATH and CRYOPOD_SKIP_GO=1");
            return None;
        }
        assert!(
            missing.is_empty(),
            "the shell goldens need {} on PATH (capture.sh uses bash, go builds the stand-in \
             agent, python3 runs tools.py, adopt runs lsof); set CRYOPOD_SKIP_GO=1 to skip on \
             purpose when only go is missing",
            missing.join(", ")
        );
        let out =
            Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("capture{}", std::process::id()));
        let _ = fs::remove_dir_all(&out);
        let run = Command::new("bash")
            .arg(golden().join("capture.sh"))
            .arg(BIN)
            .arg(&out)
            .output()
            .expect("run capture.sh");
        assert!(
            run.status.success(),
            "capture.sh failed: {}\n{}\ncapture kept at {}",
            run.status,
            String::from_utf8_lossy(&run.stderr),
            out.display()
        );
        let files: HashMap<&'static str, Vec<u8>> = FILES
            .iter()
            .map(|&f| (f, fs::read(out.join(f)).unwrap_or_default()))
            .collect();
        let all_match = files
            .iter()
            .all(|(f, got)| fs::read(golden().join(f)).is_ok_and(|want| &want == got));
        let kept = if all_match {
            let _ = fs::remove_dir_all(&out);
            None
        } else {
            eprintln!("capture kept at {}", out.display());
            Some(out)
        };
        Some(Capture { files, kept })
    })
    .as_ref()
}

fn same_as_golden(name: &str) {
    let Some(cap) = captured() else { return };
    let want = fs::read(golden().join(name)).expect("read golden");
    let got = &cap.files[name];
    assert!(
        &want == got,
        "{name} differs from the Go golden (capture kept at {}):\n--- want\n{}\n--- got\n{}",
        cap.kept.as_deref().unwrap_or(Path::new("?")).display(),
        String::from_utf8_lossy(&want),
        String::from_utf8_lossy(got)
    );
}

macro_rules! golden_tests {
    ($($test:ident => $file:literal),* $(,)?) => {
        const FILES: &[&str] = &[$($file),*];
        $(#[test] fn $test() { same_as_golden($file); })*
    };
}

golden_tests! {
    alias_matches_golden => "alias.txt",
    alias_fish_matches_golden => "alias_fish.txt",
    setup_zsh_matches_golden => "setup_zsh.txt",
    setup_zsh_yes_matches_golden => "setup_zsh_yes.txt",
    setup_zsh_again_matches_golden => "setup_zsh_again.txt",
    setup_bash_matches_golden => "setup_bash.txt",
    setup_fish_matches_golden => "setup_fish.txt",
    setup_unknown_matches_golden => "setup_unknown.txt",
    adopt_dry_run_matches_golden => "adopt_dry_run.txt",
    adopt_apply_matches_golden => "adopt_apply.txt",
    adopt_typed_matches_golden => "adopt-typed.txt",
    adopt_plain_tabs_matches_golden => "adopt_plain_tabs.txt",
}
