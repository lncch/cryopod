# cryopod Rust port design

Date: 2026-12-01. Status: draft for approval.

## Why

cryopod exists to save memory, so its own cost matters. Measured on the owner's Mac
(macOS, `footprint` tool, `phys_footprint`, median of 3 runs at 20 s idle, same idle child):

| Pod | Footprint per pod | Binary |
|---|---|---|
| Minimal Rust pod (PTY, raw mode, copy, socket, timer, JSON file) | 1.3 MB | 0.3 MB |
| Minimal Go pod (same parts) | 3.8 MB | 2.6 MB |
| cryopod v0.2.1 (Go, full) | 8.8 MB fresh, about 10 MB on real frozen pods after hours | 6.9 MB |

The owner runs 14+ pods. Go costs about 140 MB for them; a Rust port is estimated at 30 to 40 MB.
The owner said time does not matter if Rust is better. Similar tools (claude-hibernate,
Hibernaut) are written in Rust.

## Goals

1. **Same behavior as v0.2.1.** Same commands and flags (`run`, `list [--json]`, `freeze`,
   `thaw`, `adopt`, `setup`, `uninstall`, `alias`, `version`), same safety rules, same frozen
   screen text, same config file and env vars, same adapters for claude, codex, gemini and
   opencode.
2. **Works with running v0.2.1 pods.** Same state dir, same pod JSON schema, same socket
   protocol (one JSON line each way), same socket path rules (including the 100-byte fallback).
   After `brew upgrade`, the Rust `cryopod list`, `freeze` and `thaw` control Go pods that are
   still running, and the other way round.
3. **Smaller.** Footprint per idle pod at most 3 MB (firm); binary at most 4 MB (reported), measured with the
   committed script in `bench/` the same way as the table above.
4. **Proven equal.** The existing Go end-to-end suite (`internal/e2e`, black-box through a real
   PTY) passes against the Rust binary unchanged, except for one harness switch that takes the
   binary under test from `CRYOPOD_BIN`. The Go unit tests are ported to Rust tests first,
   with the same cases and expected values.
5. **Released as v0.3.0** through the same channels: GitHub Releases for macOS and Linux on
   arm64 and amd64, the `lncch/homebrew-tap` formula, and `install.sh` (same archive names).

## Non-goals

- New features or changed behavior. Bugs found while porting are fixed in both or listed.
- Windows.
- An async runtime (tokio and similar). They cost memory and the pod does not need them.

## Anti-goals

- Any regression of the v0.2 safety rules (losing a chat, unsent text or a pending prompt;
  freezing a working agent; thawing into the wrong chat).
- Breaking running v0.2.1 pods on upgrade.
- `unsafe` code without a `// SAFETY:` comment, or `unwrap()` outside tests.

## Approaches considered

| | A) Full port to Rust (chosen) | B) Port only the pod process | C) Stay on Go, trim memory |
|---|---|---|---|
| Memory per pod | ~2 to 3 MB (est.) | ~2 to 3 MB (est.) | ~6 to 8 MB at best (Go runtime floor 3.8 MB) |
| Binaries | one | two (Go CLI + Rust pod) | one |
| Effort | large | medium | small |

The owner picked a port to Rust; A is chosen over B because one binary and one language are
simpler to ship and maintain, and the main memory win is the pod either way.

## How it is built

- **One Rust crate** `cryopod` (binary), edition 2021, `rust-version` pinned in Cargo.toml.
  Modules mirror the Go packages: `help`, `procs`, `agents`, `config`, `state`, `pod`
  (unsent tracker, safety check, event loop, screen), `adopt`, `cli`.
- **Concurrency:** standard threads and channels, one thread owning all pod state (the Go
  design: readers for stdin and the PTY, a writer, a ticker, a socket acceptor, all posting to
  one loop). No async runtime.
- **Dependencies (allowed):** `libc` and `nix` (PTY, termios, signals, sysctl), `signal-hook`,
  `serde` + `serde_json`, `toml`, `rusqlite` with the `bundled` feature (Codex store, read
  only). Anything else needs a line in the PR saying why.
- **Platform code:** procargs2 on macOS via `sysctl`, `/proc` on Linux, same parsing rules and
  tests as Go (`parseProcargs` cases carry over).
- **Release:** goreleaser's Rust builder with `cargo-zigbuild` for the four targets, archive
  names unchanged, brew formula and `install.sh` unchanged. CI runs `cargo fmt --check`,
  `cargo clippy --all-targets -- -D warnings`, `cargo test`, and the Go e2e suite against the
  Rust binary, on ubuntu-latest and macos-latest.
- **Where the Go code goes:** the Go tree stays in the repo until v0.3.0 passes every gate,
  then is removed in one commit (it stays in history at tag v0.2.1). The e2e suite and its fake
  agent stay as the black-box test harness.

## Tools

- **Beautiful Rust** (github.com/morganlinton/BeautifulRust, MIT): installed as a Claude Code
  plugin (`claude plugin install beautiful-rust --marketplace morganlinton/BeautifulRust`).
  Its `rust-port` skill drives the port (tests first, idiomatic API, a `PORTING.md` listing
  every deliberate difference), `rust-review` is used in task reviews, and its
  `lints/clippy.toml` plus `[lints]` block go into the crate and run in CI with `-D warnings`.
  Installing the plugin changes the owner's Claude Code setup: owner action or approval.
- **rust-anything** (github.com/erkamyaman/rust-anything, MIT or Apache-2.0): its whole-app
  mode records CLIs and servers, which does not fit a long-running interactive PTY wrapper.
  The builder may try its Go `bridge` + `record` + `diff` on the pure functions (help parsing,
  option cleaning, the unsent tracker, procargs parsing) as an extra equality check, if a
  30-minute trial shows it works on these signatures. The Go e2e suite and the ported unit
  tests stay the required gates either way.

## Verification (definition of done)

1. Every ported unit test passes (`cargo test`), with case lists equal to the Go tests.
2. `CRYOPOD_BIN=<rust binary> go test -count=1 ./internal/e2e/` passes, twice, on macOS and
   Linux CI.
3. Clippy with the Beautiful Rust lints passes with `-D warnings`.
4. `bench/footprint.sh` shows at most 3 MB per idle pod; binary size is reported (target at most 4 MB).
5. Mixed-version check: a v0.2.1 Go pod running, the Rust `cryopod list`, `freeze`, `thaw`
   control it; a Rust pod is listed by the Go binary.
6. The v0.2 live checks are repeated with real Claude Code: Terminal.app, Ghostty, tmux, herdr
   (detection), freeze, thaw by key and command, auto-freeze, unsent-text refusal, adopt dry run.
7. A final whole-branch review on the strongest model.

## Decisions after the builder check (2026-12-01)

The designer's calls; the owner can override any of them.

1. **Which gate is firm.** The pod footprint gate (at most 3 MB per idle pod) is firm: it is the
   reason for the port. The binary size target becomes "at most 4 MB, reported" because binary
   size does not drive memory (code pages are mapped lazily and shared). Release profile:
   `opt-level = "z"`, `lto = true`, `codegen-units = 1`, `panic = "abort"`, `strip = true`.
   Measure footprint after the first working pod, before porting the rest; if it misses, find
   the cause with `footprint`/`vmmap` and fix it. Splitting pod and CLI (approach B) needs the
   owner.
2. **The e2e harness stays Go, permanently.** `internal/e2e`, its fake agent, and the small part
   of `internal/procs` it imports move to a test-only Go module under `tests/e2e/` with its own
   `go.mod`. `TestMain` builds only the fake agent and takes the binary under test from
   `CRYOPOD_BIN` (required). A Go CI job runs it against the Rust binary. All other Go code is
   deleted after v0.3.0 passes.
3. **What must match byte for byte:** the frozen screen text, `list` columns and footer,
   `list --json` field names and types, `alias` output, the `setup` block text, the command
   `adopt` types into a pane, and every skip or refusal reason (users and scripts read them).
   Each gets a golden-output test. Other messages follow the ported unit tests.
4. **Pod JSON and socket compatibility.** Rust reads files written by Go (RFC3339 with
   nanoseconds, zero time `0001-01-01T00:00:00Z`, `null` slices) and writes files Go reads:
   same field names, RFC3339 times, the zero time for unset times, unknown fields ignored on
   both sides (no `deny_unknown_fields`). Rust may not add fields in v0.3.0. The socket server
   keeps Go's limits: one connection at a time, 10 s read deadline, a fresh write deadline,
   64 KB request cap, one JSON line each way. The `time` crate (RFC3339) is added to the
   allowed dependencies. A fixture test reads real Go-written pod files.
5. **unsafe and unwrap.** All `unsafe` (openpty, `pre_exec` setsid and TIOCSCTTY, termios,
   sysctl, `execvp`) lives in one `sys` module, each block with a `// SAFETY:` comment, checked
   by clippy's `undocumented_unsafe_blocks`. No `unwrap()` or `expect()` outside tests; errors
   are returned or handled. This is not a regression of the v0.2 safety rules.
6. **Version and release.** The version comes from `Cargo.toml` via
   `env!("CARGO_PKG_VERSION")`, bumped before tagging. Releases are built on the owner's Mac as
   for v0.2: darwin arm64 and amd64 natively with rustup targets, linux arm64 and amd64 with
   `cargo-zigbuild` (bundled SQLite is plain C, which zig compiles for Linux). CI test jobs run
   natively on macos-latest and ubuntu-latest. `bench/footprint.sh` is new.
7. **Who runs the Mac-only gates.** The controller runs the footprint gate and the live checks
   on the owner's Mac, as it did for v0.2 (tmux, Terminal.app, Ghostty, herdr, real Claude Code
   in a scratch folder). No owner handoff is needed except the plugin install and the release.

## Left to the builder

Module internals, error types, the exact channel layout, which `nix` features to enable, how
the harness switch reads `CRYOPOD_BIN`, and the bench script's details within the method above.

## Owner actions

- Approve or run the Beautiful Rust plugin install.
- Approve the v0.3.0 release (push, tag, goreleaser, brew) when every gate passes.
