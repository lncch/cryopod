//! `alias`, `setup` and `adopt` against the Go v0.2.1 goldens in tests/golden. The capture is
//! tests/golden/capture.sh itself, run against the Rust binary: it builds the same isolated
//! environment (env -i, fake herdr and tmux from tests/golden/fixtures, detached stand-in
//! agents) and applies the mask rules of tests/golden/README.md while writing its output.
//! Needs `go` and `python3`, like the e2e suite.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

const BIN: &str = env!("CARGO_BIN_EXE_cryopod");

fn golden() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

/// Runs capture.sh once for all tests; returns the folder it wrote.
fn captured() -> &'static Path {
    static OUT: OnceLock<PathBuf> = OnceLock::new();
    OUT.get_or_init(|| {
        let out =
            Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("capture{}", std::process::id()));
        let _ = fs::remove_dir_all(&out);
        let run = Command::new("bash")
            .arg(golden().join("capture.sh"))
            .arg(BIN)
            .arg(&out)
            .output()
            .expect("run capture.sh (needs bash)");
        assert!(
            run.status.success(),
            "capture.sh failed: {}\n{}",
            run.status,
            String::from_utf8_lossy(&run.stderr)
        );
        out
    })
}

fn same_as_golden(name: &str) {
    let want = fs::read(golden().join(name)).expect("read golden");
    let got = fs::read(captured().join(name)).expect("read capture");
    assert!(
        want == got,
        "{name} differs from the Go golden:\n--- want\n{}\n--- got\n{}",
        String::from_utf8_lossy(&want),
        String::from_utf8_lossy(&got)
    );
}

macro_rules! golden_tests {
    ($($test:ident => $file:literal),* $(,)?) => {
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
