#!/bin/bash
# Capture the golden outputs from a cryopod binary.
#   tests/golden/capture.sh <absolute path to cryopod> <output dir>
# Every command runs under `env -i` with HOME, XDG_*, CRYOPOD_STATE and CLAUDE_CONFIG_DIR in a temp dir.
# The frozen screen is captured by the Go test TestGoldenFrozenScreen (see README.md).
set -eu
BIN=$1
OUT=$2
HERE=$(cd "$(dirname "$0")" && pwd -P)
REPO=$(cd "$HERE/../.." && pwd -P)
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd -P)
W=$(mktemp -d "${TMPDIR:-/tmp}/cpgold.XXXXXX")
W=$(cd "$W" && pwd -P)
PIDS=()
cleanup() {  pkill -f "$W/standin/claude" 2>/dev/null || true; for p in ${PIDS[@]+"${PIDS[@]}"} $(cat "$W/keepers" 2>/dev/null); do kill "$p" 2>/dev/null || true; done; rm -rf "$W"; }
trap cleanup EXIT

# detach <cmd...>: run cmd with no parent of ours (reparented to init) and print its pid. This keeps
# stand-ins out of any pod the capture itself runs under, which adopt would skip as "already under a pod".
detach() { ( "$@" >/dev/null 2>&1 </dev/null & echo $! ); }

mkdir -p "$W/cp"
cp "$BIN" "$W/cp/cryopod"
CP=$W/cp/cryopod
TOOLS="python3 -I $HERE/tools.py"

# run_cp <PATH> <state dir> <args...>: cryopod in an isolated environment, stdout only, stdin closed.
run_cp() {
  local path=$1 state=$2
  shift 2
  mkdir -p "$W/home" "$W/claude" "$W/cfg" "$W/xdg" "$W/cache"
  env -i HOME="$W/home" PATH="$path" CRYOPOD_STATE="$state" CLAUDE_CONFIG_DIR="$W/claude" \
    XDG_CONFIG_HOME="$W/cfg" XDG_STATE_HOME="$W/xdg" XDG_CACHE_HOME="$W/cache" TERM=xterm-256color \
    SHELL="${SHELL_NAME:-/bin/zsh}" FIX="${FIX:-}" "$CP" "$@" </dev/null
}

# ---- list and list --json: real Go-written pod files on live stand-in pids
SAFE=/usr/bin:/bin
for i in 1 2 3 4; do PIDS+=("$(detach sleep 600)"); done
LP=("${PIDS[@]}")
run_cp "$SAFE" "$W/empty" list >"$OUT/list_empty.txt"
run_cp "$SAFE" "$W/empty" list --json >"$OUT/list_empty.json"
$TOOLS mkstate "$REPO/tests/fixtures/pods" "$W/s_rel" relative "${LP[@]}"
$TOOLS mkstate "$REPO/tests/fixtures/pods" "$W/s_fix" fixed "${LP[@]}"
run_cp "$SAFE" "$W/s_rel" list | $TOOLS normpids "${LP[@]}" >"$OUT/list.txt"
run_cp "$SAFE" "$W/s_fix" list --json | $TOOLS normpids "${LP[@]}" >"$OUT/list.json"

# ---- alias, alias --fish: PATH holds only fake claude and codex
mkdir -p "$W/aliasbin"
printf '#!/bin/sh\n' >"$W/aliasbin/claude"; cp "$W/aliasbin/claude" "$W/aliasbin/codex"; chmod +x "$W/aliasbin/"*
run_cp "$W/aliasbin" "$W/empty" alias >"$OUT/alias.txt"
run_cp "$W/aliasbin" "$W/empty" alias --fish >"$OUT/alias_fish.txt"
run_cp "$W/aliasbin" "$W/empty" version >/dev/null  # sanity: the binary runs

# ---- setup blocks (stdin is not a terminal, so nothing is written except with --yes)
for sh in zsh bash fish; do
  SHELL_NAME=/bin/$sh run_cp "$SAFE" "$W/empty" setup | $TOOLS norm "$W/home=<HOME>" >"$OUT/setup_$sh.txt"
done
SHELL_NAME=/bin/tcsh run_cp "$SAFE" "$W/empty" setup >"$OUT/setup_unknown.txt"
SHELL_NAME=/bin/zsh run_cp "$SAFE" "$W/empty" setup --yes | $TOOLS norm "$W/home=<HOME>" >"$OUT/setup_zsh_yes.txt"
SHELL_NAME=/bin/zsh run_cp "$SAFE" "$W/empty" setup --yes | $TOOLS norm "$W/home=<HOME>" >"$OUT/setup_zsh_again.txt"

# ---- adopt --dry-run against fake herdr and tmux (never the real ones)
FIX=$W/fix
mkdir -p "$FIX" "$W/standin"
cp "$HERE"/fixtures/* "$FIX"/
(cd "$REPO/tests/e2e" && go build -o "$W/standin/claude" ./testdata/fakeagent)
export CLAUDE_CONFIG_DIR=$W/claude
stand() { # stand() <session id> <status> <wrapper: direct|sh>: prints the agent's parent (sh) or own pid
  local f=$W/in_$1
  mkfifo "$f"
  # holds the fifo open so the agent's stdin never ends; stand() runs in a subshell, so the pid goes to a file
  detach sh -c 'exec sleep 600 >"$1"' sh "$f" >>"$W/keepers"
  if [ "$3" = sh ]; then
    detach env FAKE_LOG=/dev/null FAKE_STATUS=$2 sh -c '"$1" --resume "$2" <"$3"; true' sh "$W/standin/claude" "$1" "$f"
  else
    detach env FAKE_LOG=/dev/null FAKE_STATUS=$2 sh -c 'exec "$1" --resume "$2" <"$3"' sh "$W/standin/claude" "$1" "$f"
  fi
}
P1=$(stand S1 idle direct); P2=$(stand S2 busy direct); P3=$(stand S3 idle direct); TP=$(stand S4 idle sh)
PIDS+=("$P1" "$P2" "$P3" "$TP")
for _ in $(seq 100); do
  [ -e "$W/claude/sessions" ] && [ "$(ls "$W/claude/sessions" | wc -l)" -ge 4 ] && break
  sleep 0.1
done
for s in S1 S2 S3 S4; do touch -t 202001010000 "$W/claude/projects/p/$s.jsonl"; done # idle for years
pi() { printf '{"id":"x","result":{"process_info":{"foreground_processes":[{"pid":%d,"argv0":"claude","argv":["claude"],"cwd":"/w"}]}}}' "$2" >"$FIX/pi_$1.json"; }
pi w1:p1 "$P1"; pi w1:p2 "$P2"; pi w1:p3 "$P3"
printf '%s' '{"id":"x","result":{"agents":[{"agent":"claude","pane_id":"w1:p1","agent_status":"idle"},{"agent":"claude","pane_id":"w1:p2","agent_status":"idle"},{"agent":"claude","pane_id":"w1:p3","agent_status":"idle"}]}}' >"$FIX/agents.json"
printf '%%3 %d /w\n' "$TP" >"$FIX/tmux_panes"
# The real process table also holds the owner's own plain-tab agents, so the "Plain terminal tabs"
# section is cut. Pids and the cryopod path vary per run and are masked.
FIX=$FIX run_cp "$FIX:$SAFE" "$W/adoptstate" adopt --dry-run \
  | sed '/^Plain terminal tabs/,$d' \
  | $TOOLS norm "$CP=<CRYOPOD>" \
  | $TOOLS norm "(pid $P1)=(pid 1000001)" "(pid $P2)=(pid 1000002)" "(pid $P3)=(pid 1000003)" \
      "(pid $(pgrep -P "$TP" | head -1))=(pid 1000004)" >"$OUT/adopt_dry_run.txt"
