#!/bin/sh
# Copy the working tree to the Windows test PC and run a command there.
# usage: tools/win.sh [cmd...]   (default: cargo test). PC: pc@192.168.1.24, dir C:\Users\PC\cryopod
set -e
host=${CRYOPOD_WIN_HOST:-pc@192.168.1.24}
cd "$(dirname "$0")/.."
ssh -o BatchMode=yes "$host" "if not exist C:\\Users\\PC\\cryopod mkdir C:\\Users\\PC\\cryopod" >/dev/null
git ls-files -co --exclude-standard | grep -v '^site/' | COPYFILE_DISABLE=1 tar -cf - -T - | ssh -o BatchMode=yes "$host" "cd /d C:\\Users\\PC\\cryopod && tar -xf -"
[ $# -eq 0 ] && set -- cargo test
ssh -o BatchMode=yes "$host" "cd /d C:\\Users\\PC\\cryopod && $*"
