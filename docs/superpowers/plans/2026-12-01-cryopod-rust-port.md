# cryopod Rust port Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the Go implementation of cryopod v0.2.1 with a Rust binary that behaves the same, interoperates with running Go pods, and costs at most 3 MB per idle pod.

**Architecture:** One Rust crate, modules mirroring the Go packages. Each Go package is the behavior spec for its module: port its tests first, case for case, then the code. The Go end-to-end suite moves to a standalone test module that drives whatever binary `CRYOPOD_BIN` names, and is the black-box referee for the whole port.

**Tech Stack:** Rust stable (edition 2021, `rust-version` pinned), `libc`, `nix`, `signal-hook`, `serde`, `serde_json`, `toml`, `time` (RFC3339), `rusqlite` (`bundled`, read-only); Beautiful Rust skills and lints; Go only for `tests/e2e`; goreleaser Rust builder + `cargo-zigbuild`.

**Spec:** `docs/superpowers/specs/2026-12-01-cryopod-rust-port-design.md` (read the "Decisions after the builder check" section too). Behavior spec per module: the Go source and tests at tag `v0.2.1`.

## Global Constraints

- Behavior equals v0.2.1. Byte-for-byte: frozen screen text, `list` columns and footer, `list --json` field names and types, `alias` output, the `setup` block text, the command `adopt` types into a pane, every skip or refusal reason.
- State dir, pod file names and JSON field names, socket path rules (100-byte fallback to `$TMPDIR/cryopod-<uid>/<id>.sock`, dir 0700, socket 0600) and the socket protocol (one JSON line each way; one connection at a time; 10 s read deadline; fresh write deadline; 64 KB request cap) are unchanged.
- JSON times: RFC3339 with nanoseconds as Go writes them; unset time = `0001-01-01T00:00:00Z`; Go `null` slices read as empty; unknown fields ignored when reading; Rust adds no fields in v0.3.0.
- No async runtime. Threads + channels, one thread owns pod state.
- All `unsafe` lives in `src/sys.rs`, each block with `// SAFETY:`. No `unwrap()`/`expect()` outside tests.
- `Cargo.toml` `[lints]` = Beautiful Rust `lints/lints.toml` (application set: drop the `[lib]`-only lints) plus `clippy::undocumented_unsafe_blocks = "deny"`; `clippy.toml` = Beautiful Rust `lints/clippy.toml`. Source: `~/.claude/plugins/cache/beautiful-rust/beautiful-rust/1.6.0/lints/`. Gate: `cargo clippy --all-targets -- -D warnings`.
- Release profile: `opt-level = "z"`, `lto = true`, `codegen-units = 1`, `panic = "abort"`, `strip = true`.
- Footprint gate: at most 3 MB `phys_footprint` per idle pod via `bench/footprint.sh` (firm). Binary target at most 4 MB (reported).
- Implementers follow the Beautiful Rust skills at `~/.claude/plugins/cache/beautiful-rust/beautiful-rust/1.6.0/skills/` (`rust-port/SKILL.md` for each port task, `rust-best-practices/SKILL.md` always). Each port task appends its deliberate differences to `PORTING.md`.
- macOS and Linux only. Never weaken a test. Never touch the owner's real `~/.claude`, state dir, herdr or tmux from tests.

## Review Focus

1. **Go-written pod files** (zero times, `null` slices, nanosecond times, fields Rust does not know) must load in Rust, and Rust-written files must load in Go. Owner: Task 4 (fixture test with real Go-written files) and Task 9 (mixed-version check).
2. **`panic = "abort"` skips Drop**, so a panic would leave the user's terminal in raw mode. Install a panic hook that restores the saved termios before abort. Owner: Task 7 (test: a forced panic in the pod loop leaves `stty -a` showing `icanon echo`).
3. **Non-ASCII titles and args** (Arabic session names such as `حنش`, emoji) must round-trip through pod JSON and draw correctly on the frozen screen and in `list` column widths. Owner: Task 7 (golden test with `-n 'حنش dev'`).
4. **The running binary is deleted by `brew upgrade`** while pods are frozen. Thaw spawns only the agent, so it must not need its own executable path. Owner: Task 7 (test: copy the binary, start a pod from the copy, delete the copy, freeze and thaw succeed).
5. **Linux `ps`/procps differences** (`-axo` warning on stderr, column widths). Owner: Task 3 (parser test on captured Linux output) and CI on ubuntu-latest.

---

### Task 1: Standalone e2e harness and golden captures

**Files:**
- Create: `tests/e2e/go.mod` (module `github.com/lncch/cryopod/tests/e2e`, `go 1.22`), `tests/e2e/e2e_test.go`, `tests/e2e/lag_test.go`, `tests/e2e/testdata/fakeagent/` (moved from `internal/e2e`), `tests/e2e/procsutil.go` (the parts of `internal/procs` the suite uses, copied)
- Create: `tests/golden/` (captured from the Go v0.2.1 binary), `tests/fixtures/pods/` (real Go-written pod files: awake, frozen, with zero times, with `null` args)
- Delete: `internal/e2e/`

- [ ] **Step 1:** Move the suite. `TestMain` builds only the fake agent; the binary under test comes from `CRYOPOD_BIN` (absolute path, required: fail with a clear message if unset). Remove the import of `internal/procs`.
- [ ] **Step 2:** `go build -o /tmp/cp-go .` at the repo root, then `cd tests/e2e && CRYOPOD_BIN=/tmp/cp-go go test -count=1 ./...` → PASS (baseline against Go).
- [ ] **Step 3:** Capture goldens from the Go binary with fixed inputs, each as a file plus the exact command in `tests/golden/README.md`: frozen screen bytes (fake agent, fixed title `fake chat`, fixed clock via `CRYOPOD_TEST_NOW` if the Go code lacks it: then capture with the date line masked and record the mask rule), `list` and `list --json` for a fixed state dir, `alias` and `alias --fish` with a fixed PATH, the `setup` blocks (zsh, bash, fish), and `adopt --dry-run` output for the fake herdr/tmux fixtures used by `internal/adopt` tests.
- [ ] **Step 4:** Copy real pod files written by the Go binary into `tests/fixtures/pods/` (one awake, one frozen, one never-frozen with zero `frozen_at`, one with `"args": null`).
- [ ] **Step 5:** CI: add a job to `.github/workflows/test.yml` that builds the Go binary and runs `tests/e2e` against it (replaced by the Rust binary in Task 10). Commit `test: standalone e2e harness, goldens and pod fixtures`.

### Task 2: Crate scaffold, sys layer, pass-through pod, footprint bench

**Files:**
- Create: `Cargo.toml`, `clippy.toml`, `src/main.rs`, `src/sys.rs`, `src/cli.rs` (dispatch skeleton: `version` and `run` only), `src/pod/mod.rs` (minimal proxy), `bench/footprint.sh`, `PORTING.md`, `rust-toolchain.toml` (pinned stable)

**Interfaces:**
- Produces: `sys::openpty(ws: &Winsize) -> io::Result<(OwnedFd, OwnedFd)>`, `sys::spawn_on_pty(cmd: &mut Command, slave: &OwnedFd) -> io::Result<Child>` (setsid + TIOCSCTTY in `pre_exec`), `sys::RawMode::enable(fd) -> io::Result<RawMode>` (restores on drop and via `sys::restore_on_panic()`), `sys::winsize(fd) -> io::Result<Winsize>`, `sys::set_winsize(fd, &Winsize)`, `sys::exec_as(argv0: &str, path: &Path, args: &[String], env: &[(String, String)]) -> io::Error`; `cli::main(args: Vec<String>) -> i32`; `pub const VERSION: &str = env!("CARGO_PKG_VERSION")` (Cargo version `0.3.0-dev`).

- [ ] **Step 1:** Scaffold with the Global Constraints' lints, profile and toolchain. `cargo clippy --all-targets -- -D warnings` clean on an empty `main`.
- [ ] **Step 2:** `cryopod version` prints `cryopod 0.3.0-dev`. `cryopod run <agent> [args]` with no freezing yet: pass-through rules (non-TTY or unsupported agent or one-shot → exec the agent), else re-exec self with argv[0] = agent name (`CRYOPOD_POD=1`, stripped from the child env), raw mode, PTY child, copy both ways, SIGWINCH resize, exit with the child's code, terminal restored.
- [ ] **Step 3:** `bench/footprint.sh <binary>`: the method from the spec (private tmux server, fake agent child, 20 s idle, `footprint` `phys_footprint` of the pod process found by its executable, 3 runs, median). Run it on the Rust binary and on `/tmp/cp-go`; record both in `PORTING.md`. Gate: Rust ≤ 3 MB. If it misses, stop and report (do not continue to Task 3).
- [ ] **Step 4:** Commit `feat(rust): scaffold, sys layer, pass-through pod, footprint bench`.

### Task 3: `help` and `procs`

**Files:** `src/help.rs`, `src/procs/mod.rs`, `src/procs/argv.rs` (pure `parse_procargs`, `parse_etime`, ps-line parser; cfg-gated darwin sysctl and linux `/proc` readers call `sys`), tests in each module.

**Interfaces (Produces):**
- `help::Kind { Bool, Value, Optional, Many }`, `help::Help { flags: HashMap<String, Kind>, cmds: HashSet<String> }`, `help::parse(text: &str, prog: &str) -> Help`, `help::positionals(args: &[String], flags: &HashMap<String, Kind>) -> Vec<String>`, `help::clean(args: &[String], flags: &HashMap<String, Kind>, drop: &HashSet<&str>, mode: Positionals) -> Vec<String>` with `enum Positionals { Keep, Drop }` (no bool params), `help::load(state_dir: &Path, bin: &Path, sub: &[&str]) -> Help` (same cache key and JSON shape as Go: `sha1(realpath|mtime_ns|size|sub)[:16]`).
- `procs::Proc { pid: i32, ppid: i32, uid: u32, rss_kb: u64, elapsed: Duration, comm: String, args: String }`, `procs::Table`, `procs::snapshot() -> io::Result<Table>`, `Table::{descendants, tree_mb, ancestors, busy_shells(pid, min: Duration), agent_children(pid, names: &[&str])}`, `procs::argv(pid) -> io::Result<Vec<String>>`, `procs::exec_path(pid) -> io::Result<PathBuf>` (trims ` (deleted)` on Linux), `procs::start_time(&Table, pid) -> Option<SystemTime>`.

- [ ] **Step 1:** Port `internal/help/help_test.go` and `internal/procs/*_test.go` to Rust tests, same cases and expected values, plus a parser test on a captured Linux `ps -axo pid=,ppid=,uid=,rss=,etime=,args=` sample (Review Focus 5). Run → FAIL (not defined).
- [ ] **Step 2:** Implement. **Step 3:** `cargo test help:: procs::` → PASS; clippy clean.
- [ ] **Step 3b (optional, 30 min cap, non-gating):** try rust-anything's Go `bridge` + `record` + `diff` on `help.Parse`, `help.Clean` and `parse_procargs` (per the spec's Tools section). Record in `PORTING.md` whether it worked and any mismatches found; mismatches are fixed and get a ported test.
- [ ] **Step 4:** Commit `feat(rust): help and procs`.

### Task 4: `config`, `state`, socket control

**Files:** `src/config.rs`, `src/state/mod.rs`, `src/state/control.rs`, `src/state/gotime.rs` (serde for Go `time.Time`).

**Interfaces (Produces):** `config::Config { idle_minutes: f64, wake_on_focus: bool }`, `config::load(agent: &str) -> Config` (same layering and the claude-only env rule); `state::Pod` with exactly the v0.2.1 fields and JSON names (`id, agent, bin, name, cwd, home, tty, args, child, started, state, sid, title, mb, frozen_at, resume, why_awake, socket, idle_since`); `state::{state_dir, pods_dir, save, load, list, remove}`; `state::Request { op, force, caller, min_idle_seconds }`, `state::Reply { ok, error, pod }`; `state::serve(id: i32, handler: impl Fn(Request) -> Reply + Send + 'static) -> io::Result<Server>` (`Server::stop`), `state::call(id: i32, req: &Request, timeout: Duration) -> io::Result<Reply>`.

- [ ] **Step 1:** Port `config_test.go` and `state_test.go` (layers, save/load/list cleanup of dead and v0.1 files, ids ≤ 0 skipped, concurrent save, slow handler still replies, socket dir ownership and 0700, socket fallback for long paths, transient accept errors). Add `loads_go_written_pods` over `tests/fixtures/pods/*` and `go_reads_rust_pods` (write with Rust, then `cd tests/e2e && go run ./cmd/readpod <file>` — add that tiny Go reader in this task) (Review Focus 1). → FAIL.
- [ ] **Step 2:** Implement. **Step 3:** tests PASS; clippy clean. **Step 4:** Commit `feat(rust): config, state, control socket`.

### Task 5: Agent adapters

**Files:** `src/agents/{mod,claude,codex,gemini,opencode}.rs`.

**Interfaces (Produces):** `agents::Info { sid, title, busy_known, busy, active: SystemTime, empty, pinned, pinned_why }`, `agents::PodView { child, child_tree, cwd, started, args, recorded, home }`, `agents::FindError { Ambiguous(String), Io(io::Error), Store(String) }`, `trait Agent { name, home, interactive(&[String]) -> bool, recorded_id(&[String]) -> Option<String>, find(&PodView) -> Result<Option<Info>, FindError>, resume_argv(name, args, &Info) -> Vec<String> }`, `agents::new(name, bin: &Path, state_dir: &Path) -> Option<Box<dyn Agent>>`, `agents::names() -> [&str; 4]`. Codex opens the highest `state_*.sqlite` read-only (`SQLITE_OPEN_READ_ONLY`, URI-escaped path).

- [ ] **Step 1:** Port `internal/agents/agents_test.go` case for case (pid files incl. bridge pinning and missing status → `busy_known = false`; codex/gemini/opencode born-after, older, other folder, ambiguous, recorded-vs-fresh refusal, missing store; resume argv table). → FAIL. **Step 2:** Implement. **Step 3:** PASS, clippy clean. **Step 4:** Commit `feat(rust): agent adapters`.

### Task 6: Unsent tracker and safety check

**Files:** `src/pod/unsent.rs`, `src/pod/safety.rs`.

**Interfaces (Produces):** `Unsent::{new, feed(&[u8]), pending() -> bool, reset(), take_sent() -> Vec<String>}`; `safety::Input { info: Option<Info>, find_err: Option<String>, unsent: bool, last_key, last_output, idle_for: Duration, busy_shells: usize, agent_children: usize, caller_is_descendant: bool, loop_pinned: bool, force: Force, now }` with `enum Force { Yes, No }`, `safety::check(&Input) -> Option<String>` (None = may freeze), `safety::idle_ref(&Input) -> SystemTime`. Reasons and order exactly as Go.

- [ ] **Step 1:** Port `unsent_test.go` (every table case, split feeds, APC/PM/SOS/OSC/DCS caps, CSI-u, DECRPM, Tab and Ctrl+R/V/Y, `\n` as text, Esc-then-key) and `safety_test.go`. → FAIL. **Step 2:** Implement as a byte state machine. **Step 3:** PASS. **Step 4:** Commit `feat(rust): unsent tracker and safety`.

### Task 7: The pod and `run` / `list` / `freeze` / `thaw`

**Files:** `src/pod/{mod,event_loop,proxy,screen}.rs`, `src/cli/{mod,run,list,freeze}.rs`.

**Interfaces (Consumes):** Tasks 2-6. **Produces:** `pod::run(agent: Box<dyn Agent>, name: &str, args: &[String], cfg: Config) -> i32`; CLI subcommands with v0.2.1 flags.

Event loop as in Go `internal/pod/pod.go`: one owner thread; inputs = stdin chunks with arrival time, PTY output (generation-tagged), child exit, SIGWINCH/SIGHUP/SIGTERM via `signal-hook`, tick (30 s; `CRYOPOD_TICK` override; background gather off the loop with a generation check), control requests over a channel. Same q rules (300 ms window, only after the screen is drawn, socket thaw drops a waiting q), wake-key delivery (300 ms quiet, 5 s max), pending-freeze expiry (first user byte or 2 × wait), `/loop`//`/schedule` pin, wake_on_focus, freeze reset sequence. Panic hook restores termios (Review Focus 2).

- [ ] **Step 1:** Port `internal/pod/pod.go` behavior tests that are unit-level; add Rust tests for Review Focus 2 (forced panic restores termios, via a test-only env hook), 3 (`-n 'حنش dev'`: pod JSON round-trip, frozen-screen golden, `list` alignment), 4 (start from a copied binary, delete it, freeze and thaw succeed). → FAIL.
- [ ] **Step 2:** Implement. Golden tests compare against `tests/golden/` (frozen screen, `list`, `list --json`).
- [ ] **Step 3:** `cargo build --release && cd tests/e2e && CRYOPOD_BIN=$PWD/../../target/release/cryopod go test -count=1 ./...` → PASS, run twice. Re-run `bench/footprint.sh` → ≤ 3 MB, recorded in `PORTING.md`.
- [ ] **Step 4:** Commit `feat(rust): pod, run, list, freeze, thaw`.

### Task 8: `adopt`, `setup`, `uninstall`, `alias`

**Files:** `src/adopt/{mod,herdr,tmux,screen}.rs`, `src/cli/{adopt,setup}.rs`.

- [ ] **Step 1:** Port `internal/adopt/adopt_test.go` (fake `herdr`/`tmux` on PATH, ANSI faint prompt rules, continuation lines, box-edge rule, root-owned ancestors, missing table entry fails closed, control chars, plain tabs, stable PATH symlink, no-server tmux silence, Apply recheck, type failure message, leak guard) and `internal/cli/setup_test.go` (guarded blocks, old bodies removed, symlinked rc, mode kept, no-tty). Golden: `alias`, `alias --fish`, setup blocks, `adopt --dry-run` against the fixtures. → FAIL.
- [ ] **Step 2:** Implement. **Step 3:** PASS, clippy clean, no leaked stand-ins after `cargo test`. **Step 4:** Commit `feat(rust): adopt, setup, uninstall, alias`.

### Task 9: Mixed versions, footprint, live checks

**Files:** `docs/live-tests.md` (new section "v0.3.0 (Rust)"), `PORTING.md`.

- [ ] **Step 1: Mixed versions.** With the Go v0.2.1 binary, start a pod (fake agent, isolated state); with the Rust binary, `list`, `freeze`, `thaw` it; then the reverse. Record commands and output.
- [ ] **Step 2: Footprint.** `bench/footprint.sh` on Rust and Go; record medians and binary sizes.
- [ ] **Step 3: Live (controller runs this on the owner's Mac).** Real Claude Code in a scratch folder: tmux, Terminal.app, Ghostty (APC reply), herdr detection; freeze, thaw by key and by command, auto-freeze (`CRYOPOD_IDLE_MINUTES=1`), unsent refusal, `adopt --dry-run` on the owner's panes (dry run only). Record PASS/FAIL with evidence.
- [ ] **Step 4:** Commit `test: v0.3.0 mixed-version, footprint and live results`.

### Task 10: CI, release config, remove Go, docs

**Files:** `.github/workflows/test.yml`, `.goreleaser.yaml`, `README.md`, delete `main.go`, `go.mod`, `go.sum`, `internal/` (Go), keep `tests/e2e/`.

- [ ] **Step 1:** CI: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, then the e2e job builds the Rust release binary and runs `tests/e2e` with `CRYOPOD_BIN`; both on ubuntu-latest and macos-latest.
- [ ] **Step 2:** `.goreleaser.yaml`: Rust builder, darwin arm64/amd64 native, linux arm64/amd64 via `cargo-zigbuild`; archive names `cryopod_{{.Version}}_{{.Os}}_{{.Arch}}` unchanged; brew formula unchanged; version from `Cargo.toml`. `goreleaser release --snapshot --clean --skip=publish` builds all four; the darwin/arm64 binary prints the version; `install.sh` installs from the snapshot via `CRYOPOD_DOWNLOAD_BASE`.
- [ ] **Step 3:** Delete the Go implementation (history keeps it at `v0.2.1`). README: one line that cryopod is written in Rust and the footprint numbers from Task 9. `PORTING.md` final.
- [ ] **Step 4:** Full gate: `cargo test`, e2e against Rust twice, clippy, snapshot release. Commit `chore: remove Go implementation; Rust CI and release`. Tagging, pushing and publishing v0.3.0 wait for the owner.
