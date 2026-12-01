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
cleanup() { # kills only pids this script started (agent children of the sh wrapper are in PIDS too)
  for p in ${PIDS[@]+"${PIDS[@]}"} $(cat "$W/keepers" 2>/dev/null); do kill "$p" 2>/dev/null || true; done; rm -rf "$W"
}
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
for i in 1 2 3 4 5; do PIDS+=("$(detach sleep 600)"); done
LP=("${PIDS[@]}")
run_cp "$SAFE" "$W/empty" list >"$OUT/list_empty.txt"
run_cp "$SAFE" "$W/empty" list --json >"$OUT/list_empty.json"
$TOOLS mkstate "$REPO/tests/fixtures/pods" "$W/s_fix" fixed "${LP[@]}"
run_cp "$SAFE" "$W/s_fix" list --json | $TOOLS normpids "${LP[@]}" >"$OUT/list.json"
# built last, right before its run: the "20 s" row tolerates under 0.75 s between the two
$TOOLS mkstate "$REPO/tests/fixtures/pods" "$W/s_rel" relative "${LP[@]}"
run_cp "$SAFE" "$W/s_rel" list | $TOOLS normpids "${LP[@]}" >"$OUT/list.txt"

# ---- alias, alias --fish: PATH holds only fake claude and codex
mkdir -p "$W/aliasbin"
printf '#!/bin/sh\n' >"$W/aliasbin/claude"; cp "$W/aliasbin/claude" "$W/aliasbin/codex"; chmod +x "$W/aliasbin/"*
run_cp "$W/aliasbin" "$W/empty" alias >"$OUT/alias.txt"
run_cp "$W/aliasbin" "$W/empty" alias --fish >"$OUT/alias_fish.txt"
# version: only the "cryopod " prefix is compared; the number is the build's own
VER=$(run_cp "$SAFE" "$W/empty" version)
case $VER in "cryopod "[0-9]*) ;; *) echo "version output has the wrong shape: $VER" >&2; exit 1 ;; esac
echo "cryopod <VERSION>" >"$OUT/version.txt"

# ---- setup blocks (stdin is not a terminal, so nothing is written except with --yes)
for sh in zsh bash fish; do
  SHELL_NAME=/bin/$sh run_cp "$SAFE" "$W/empty" setup | $TOOLS norm "$W/home=<HOME>" >"$OUT/setup_$sh.txt"
done
SHELL_NAME=/bin/tcsh run_cp "$SAFE" "$W/empty" setup >"$OUT/setup_unknown.txt"
SHELL_NAME=/bin/zsh run_cp "$SAFE" "$W/empty" setup --yes | $TOOLS norm "$W/home=<HOME>" >"$OUT/setup_zsh_yes.txt"
SHELL_NAME=/bin/zsh run_cp "$SAFE" "$W/empty" setup --yes | $TOOLS norm "$W/home=<HOME>" >"$OUT/setup_zsh_again.txt"

# ---- adopt against fake herdr and tmux (never the real ones)
FIX=$W/fix
mkdir -p "$FIX" "$W/standin" "$W/work"
cp "$HERE"/fixtures/* "$FIX"/
(cd "$REPO/tests/e2e" && go build -o "$W/standin/claude" ./testdata/fakeagent)
export CLAUDE_CONFIG_DIR=$W/claude
die() { echo "capture.sh: $*" >&2; exit 1; }
# stand <session id> <status> <direct|sh>: a detached agent reading a fifo kept open by a sleeper.
# Prints the pid of the process it started (the agent itself, or the sh that parents it).
stand() {
  local f=$W/in_$1
  mkfifo "$f"
  # stand() runs in a subshell, so the sleeper's pid goes to a file
  detach sh -c 'exec sleep 600 >"$1"' sh "$f" >>"$W/keepers"
  if [ "$3" = sh ]; then
    detach env FAKE_LOG=/dev/null FAKE_STATUS=$2 sh -c '"$1" --resume "$2" <"$3"; true' sh "$W/standin/claude" "$1" "$f"
  else
    detach env FAKE_LOG=/dev/null FAKE_STATUS=$2 sh -c 'exec "$1" --resume "$2" <"$3"' sh "$W/standin/claude" "$1" "$f"
  fi
}
# stand_pty <session id>: like stand ... sh, but on a terminal of its own, as in a real tmux pane:
# adopt only takes a pane's foreground program. Prints the pid of the python process holding the
# terminal; under it runs sh, and under sh the agent.
stand_pty() {
  detach env FAKE_LOG=/dev/null FAKE_STATUS=idle python3 -I -c '
import os, sys
pid, fd = os.forkpty()
if pid == 0:
    os.execvp(sys.argv[1], sys.argv[1:])
while True:
    try:
        if not os.read(fd, 4096):
            break
    except OSError:
        break
os.waitpid(pid, 0)
' sh -c '"$1" --resume "$2"; true' sh "$W/standin/claude" "$1"
}
P1=$(stand S1 idle direct); P2=$(stand S2 busy direct); P3=$(stand S3 idle direct); TP=$(stand_pty S4)
P5=$(cd "$W/work" && stand S5 idle direct) # in no pane: shows up under "Plain terminal tabs"
PIDS+=("$P1" "$P2" "$P3" "$TP" "$P5")
# the agent under the tmux pane's shell (python, then sh, then the agent): wait for it explicitly
P4=
for _ in $(seq 100); do
  TSH=$(pgrep -P "$TP" | head -1 || true)
  [ -n "$TSH" ] && P4=$(pgrep -P "$TSH" | head -1 || true)
  [ -n "$P4" ] && break; sleep 0.1
done
[ -n "$P4" ] || die "the agent under the tmux shell did not start"
PIDS+=("$TSH" "$P4")
for pid in "$P1" "$P2" "$P3" "$P4" "$P5"; do
  ok=
  for _ in $(seq 100); do [ -e "$W/claude/sessions/$pid.json" ] && ok=1 && break; sleep 0.1; done
  [ -n "$ok" ] || die "agent $pid wrote no session file"
done
for s in S1 S2 S3 S4 S5; do
  for _ in $(seq 100); do [ -e "$W/claude/projects/p/$s.jsonl" ] && break; sleep 0.1; done
  [ -e "$W/claude/projects/p/$s.jsonl" ] || die "no transcript for $s"
  touch -t 202001010000 "$W/claude/projects/p/$s.jsonl" # idle for years
done
pi() { printf '{"id":"x","result":{"process_info":{"foreground_processes":[{"pid":%d,"argv0":"claude","argv":["claude"],"cwd":"/w"}]}}}' "$2" >"$FIX/pi_$1.json"; }
pi w1:p1 "$P1"; pi w1:p2 "$P2"; pi w1:p3 "$P3"
printf '%s' '{"id":"x","result":{"agents":[{"agent":"claude","pane_id":"w1:p1","agent_status":"idle"},{"agent":"claude","pane_id":"w1:p2","agent_status":"idle"},{"agent":"claude","pane_id":"w1:p3","agent_status":"idle"}]}}' >"$FIX/agents.json"
printf '%%3 %d /w\n' "$TP" >"$FIX/tmux_panes"
mask() { $TOOLS norm "$CP=<CRYOPOD>" "$W=<WORK>" "(pid $P1=(pid 1000001" "(pid $P2=(pid 1000002" \
  "(pid $P3=(pid 1000003" "(pid $P4=(pid 1000004" "(pid $P5=(pid 1000005"; }
# "Plain terminal tabs" lists every agent the machine runs outside herdr and tmux, so only the header
# and our own stand-in's line (pid P5) are kept; for the pane lines the whole section is cut.
FIX=$FIX run_cp "$FIX:$SAFE:/usr/sbin" "$W/adoptstate" adopt --dry-run >"$W/dry.txt"
sed '/^Plain terminal tabs/,$d' "$W/dry.txt" | mask >"$OUT/adopt_dry_run.txt"
grep -E "^Plain terminal tabs|^  claude \(pid $P5[,)]" "$W/dry.txt" | mask >"$OUT/adopt_plain_tabs.txt"
[ "$(wc -l <"$OUT/adopt_plain_tabs.txt")" -eq 2 ] || { cat "$W/dry.txt" >&2; die "plain-tab section lacks the header or the stand-in line (pid $P5)"; }
# The real run: stops the agents and types into the fake panes. The fakes log what they were told.
FIX=$FIX run_cp "$FIX:$SAFE:/usr/sbin" "$W/adoptstate" adopt | sed '/^Plain terminal tabs/,$d' | mask >"$OUT/adopt_apply.txt"
[ -s "$FIX/log" ] || die "the fakes logged nothing"
mask <"$FIX/log" >"$OUT/adopt-typed.txt"
