#!/bin/bash
# Used by demo.tape. Builds a tmux session with two pods and a shell, then drives it.
# Needs DEMO_BIN (dir with cryopod and the fake claude), CLAUDE_CONFIG_DIR, CRYOPOD_STATE, FAKE_LOG in the env.
# never run a real agent by mistake
[ "$(command -v claude)" = "$DEMO_BIN/claude" ] || { echo "claude is not the fake one" >&2; exit 1; }
[ "$(command -v cryopod)" = "$DEMO_BIN/cryopod" ] || { echo "cryopod is not the demo build" >&2; exit 1; }
[ -n "$CRYOPOD_STATE" ] || { echo "CRYOPOD_STATE is not set" >&2; exit 1; }
T="tmux -L cryodemo"
$T kill-server 2>/dev/null
$T -f /dev/null new-session -d -s d -x 100 -y 28 -c "$PWD" "bash --norc --noprofile"
$T set -g default-command "bash --norc --noprofile"
$T set -g status off
$T set -g pane-border-style fg=colour240
$T split-window -f -v -l 55% -t d:0.0
$T split-window -h -t d:0.0
for p in 0 1 2; do $T send-keys -t d:0.$p "export PS1='\$ '; clear" Enter; done
sleep 1
$T send-keys -t d:0.0 "# pod 1: freezes after 3 s idle" Enter
$T send-keys -t d:0.0 "CRYOPOD_IDLE_MINUTES=0.05 CRYOPOD_TICK=1s cryopod run claude" Enter
$T send-keys -t d:0.1 "# pod 2: default, 30 min" Enter
$T send-keys -t d:0.1 "cryopod run claude" Enter
sleep 2
$T send-keys -t d:0.2 "cryopod list" Enter
sleep 6
$T send-keys -t d:0.2 "cryopod list" Enter
sleep 3
$T send-keys -t d:0.0 "x"
sleep 3
$T send-keys -t d:0.2 "cryopod list" Enter
sleep 3
