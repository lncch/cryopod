// Package procs reads the process table and exact argv of running processes.
package procs

import (
	"os/exec"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"time"
)

type Proc struct {
	PID, PPID, RSSKB, UID int
	Elapsed               time.Duration
	Comm, Args            string
}

type Table map[int]Proc

var shells = []string{"bash", "zsh", "sh", "fish", "dash"}

// parseEtime reads ps etime: [[dd-]hh:]mm:ss.
func parseEtime(s string) (time.Duration, error) {
	var days int64
	if d, rest, ok := strings.Cut(s, "-"); ok {
		n, err := strconv.ParseInt(d, 10, 64)
		if err != nil {
			return 0, err
		}
		days, s = n, rest
	}
	var secs int64
	for _, f := range strings.Split(s, ":") {
		n, err := strconv.ParseInt(f, 10, 64)
		if err != nil {
			return 0, err
		}
		secs = secs*60 + n
	}
	return time.Duration(secs+days*86400) * time.Second, nil
}

// Snapshot lists every process with one ps call.
func Snapshot() (Table, error) {
	out, err := exec.Command("ps", "-axo", "pid=,ppid=,uid=,rss=,etime=,args=").Output()
	if err != nil {
		return nil, err
	}
	t := Table{}
	for _, line := range strings.Split(string(out), "\n") {
		f := strings.Fields(line)
		if len(f) < 6 {
			continue
		}
		pid, e1 := strconv.Atoi(f[0])
		ppid, e2 := strconv.Atoi(f[1])
		uid, e5 := strconv.Atoi(f[2])
		rss, e3 := strconv.Atoi(f[3])
		el, e4 := parseEtime(f[4])
		if e1 != nil || e2 != nil || e3 != nil || e4 != nil || e5 != nil {
			continue
		}
		// args is the rest of the line after four fields, spaces kept.
		args := strings.TrimSpace(line)
		for i := 0; i < 5; i++ {
			args = strings.TrimSpace(args[strings.IndexAny(args, " \t"):])
		}
		t[pid] = Proc{pid, ppid, rss, uid, el, strings.TrimLeft(filepath.Base(f[5]), "-"), args}
	}
	return t, nil
}

func (t Table) Descendants(pid int) []int {
	kids := map[int][]int{}
	for p, r := range t {
		kids[r.PPID] = append(kids[r.PPID], p)
	}
	var out []int
	todo := []int{pid}
	for len(todo) > 0 {
		n := todo[len(todo)-1]
		todo = todo[:len(todo)-1]
		for _, c := range kids[n] {
			out = append(out, c)
			todo = append(todo, c)
		}
	}
	return out
}

// TreeMB is the resident memory of pid plus its descendants, in MB.
func (t Table) TreeMB(pid int) int {
	kb := 0
	for _, p := range append([]int{pid}, t.Descendants(pid)...) {
		kb += t[p].RSSKB
	}
	return kb / 1024
}

func (t Table) Ancestors(pid int) map[int]bool {
	seen := map[int]bool{}
	for pid > 1 && !seen[pid] {
		seen[pid] = true
		pid = t[pid].PPID
	}
	return seen
}

// BusyShells: shells under pid older than min, a background command may still run.
func (t Table) BusyShells(pid int, min time.Duration) []int {
	var out []int
	for _, p := range t.Descendants(pid) {
		r := t[p]
		if slices.Contains(shells, r.Comm) && r.Elapsed > min && !strings.Contains(r.Args, "statusline") {
			out = append(out, p)
		}
	}
	return out
}

// AgentChildren: descendants of pid whose comm is an agent name (subagents).
func (t Table) AgentChildren(pid int, names []string) []int {
	var out []int
	for _, p := range t.Descendants(pid) {
		if slices.Contains(names, t[p].Comm) {
			out = append(out, p)
		}
	}
	return out
}

// StartTime is now minus the process's elapsed time; zero if pid is unknown.
func StartTime(t Table, pid int) time.Time {
	r, ok := t[pid]
	if !ok {
		return time.Time{}
	}
	return time.Now().Add(-r.Elapsed)
}

// trimDeleted drops the " (deleted)" suffix Linux adds to /proc/pid/exe when the file was replaced on disk.
func trimDeleted(p string) string { return strings.TrimSuffix(p, " (deleted)") }
