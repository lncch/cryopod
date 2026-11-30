#!/usr/bin/env python3
"""Helpers for capture.sh: build a pod state dir from real Go-written fixtures, and normalize output.

  tools.py mkstate <pods-fixture-dir> <state-dir> relative|fixed <pid> <pid> <pid> <pid>
  tools.py norm <literal>=<replacement> ...        (stdin -> stdout, plain string replacement)
  tools.py normpids <pid>...                       (stdin -> stdout; pid N -> 1000001, 1000002, ...)
"""
import json, os, re, sys
from datetime import datetime, timedelta, timezone


def iso(dt):
    return dt.strftime("%Y-%m-%dT%H:%M:%S.%f")[:-3] + "Z"


def mkstate(fix, dest, mode, pids):
    pods = os.path.join(dest, "pods")
    os.makedirs(pods, exist_ok=True)
    now = datetime.now(timezone.utc)
    zero = "0001-01-01T00:00:00Z"
    ago = (lambda s: iso(now - timedelta(seconds=s))) if mode == "relative" else (lambda s: "2026-01-01T10:00:00Z")
    # machine-independent paths: the fixtures hold the temp paths of the run that wrote them
    common = dict(bin="/fixture/bin/claude", cwd="/fixture/work", home="/fixture/claude")
    # (fixture, edits). Roles go to pids in lexicographic order of their text, which is the order list reads files.
    # Ages sit well inside list's buckets: "N s" truncates, "N min" floors, then "H h M min".
    roles = [
        ("awake", dict(title="refactor parser", mb=120, idle_since=ago(630))),  # 10 min 30 s -> "10 min"
        ("frozen", dict(title="write docs", mb=5, frozen_at=ago(5430), idle_since=ago(5430))),  # -> "1 h 30 min"
        ("awake", dict(title="a very long title that goes past the forty character cut", mb=300,
                       why_awake="background command running", idle_since=ago(90))),  # 1 min 30 s -> "1 min"
        ("never-frozen-no-args", dict(cwd="/fixture/work/demo project", title="", mb=0)),  # zero times -> "?"
        ("awake", dict(title="quick fix", mb=80, idle_since=ago(20.25))),  # -> "20 s" (needs a run under 0.75 s)
    ]
    for pid, (name, edits) in zip(sorted(pids, key=str), roles):
        with open(os.path.join(fix, name + ".json")) as f:
            p = json.load(f)
        p.update(common)
        p.update(edits)
        p["id"] = int(pid)
        p["socket"] = "/nonexistent/%s.sock" % pid
        p["child"] = 0
        if mode == "fixed":
            p["started"] = "2026-01-01T09:00:00Z"
        with open(os.path.join(pods, "%s.json" % pid), "w") as f:
            json.dump(p, f, separators=(",", ":"))


def main():
    cmd, a = sys.argv[1], sys.argv[2:]
    if cmd == "mkstate":
        mkstate(a[0], a[1], a[2], a[3:])
    elif cmd == "norm":
        s = sys.stdin.buffer.read().decode()
        for kv in a:
            k, v = kv.split("=", 1)
            s = s.replace(k, v)
        sys.stdout.write(s)
    elif cmd == "normpids":
        s = sys.stdin.buffer.read().decode()
        for i, pid in enumerate(sorted(a, key=str)):
            new = 1000001 + i
            # the list ID column is right-aligned (%7d): the padding depends on the real pid's width
            s = re.sub(r"^ *%s\b" % re.escape(pid), "%7d" % new, s, flags=re.M)
            s = re.sub(r"\b%s\b" % re.escape(pid), str(new), s)
        sys.stdout.write(s)


main()
