// Package adopt moves agents that already run in herdr or tmux panes into pods, in place:
// stop the agent, then type `cryopod run <resume command>` into the pane. Losing unsent
// typed text is the worst failure, so anything not proven safe is skipped.
package adopt

import (
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"slices"
	"strings"
	"syscall"
	"time"

	"github.com/lncch/cryopod/internal/agents"
	"github.com/lncch/cryopod/internal/pod"
	"github.com/lncch/cryopod/internal/procs"
	"github.com/lncch/cryopod/internal/state"
)

// Unverified is the Skip text for agents whose screen cannot be checked; --include-unverified waives it.
const Unverified = "cannot check for unsent text"

const (
	minIdle  = 2 * time.Minute
	bgMin    = 15 * time.Second
	exitWait = 20 * time.Second
)

type Candidate struct {
	Mux, Pane string
	PID       int
	Agent     string
	Argv      []string
	Skip      string // why this one is left alone; empty when safe to adopt
	Command   string // what Apply types into the pane
}

// pane is one agent process a multiplexer showed us.
type pane struct {
	id   string
	pid  int
	name string
	argv []string
	cwd  string
}

type mux struct {
	name  string
	panes func(procs.Table) ([]pane, error)
	read  func(id string) (string, error)
	typ   func(id, cmd string) error
}

var muxes = []mux{herdrMux, tmuxMux}

// findInfo is a hook so tests need no real agent session store.
var findInfo = func(a agents.Agent, v agents.PodView) (*agents.Info, error) { return a.Find(v) }

// cryopodCmd is how the typed command starts: plain `cryopod` when it is on PATH.
var cryopodCmd = func() string {
	if _, err := exec.LookPath("cryopod"); err == nil {
		return "cryopod"
	}
	if exe, err := os.Executable(); err == nil {
		return shellQuote(exe)
	}
	return "cryopod"
}

var (
	emptyPrompt = regexp.MustCompile(`^\s*[│|]?\s*❯\s*[│|]?\s*$`)
	textPrompt  = regexp.MustCompile(`^\s*[│|]?\s*❯\s*[^│|\s]`)
)

// promptEmpty is true only when the screen shows an empty Claude prompt line and no prompt line with text.
func promptEmpty(screen string) bool {
	found := false
	for _, l := range strings.Split(screen, "\n") {
		if textPrompt.MatchString(l) {
			return false
		}
		if emptyPrompt.MatchString(l) {
			found = true
		}
	}
	return found
}

var safeWord = regexp.MustCompile(`^[A-Za-z0-9_@%+=:,./-]+$`)

func shellQuote(s string) string {
	if safeWord.MatchString(s) {
		return s
	}
	return "'" + strings.ReplaceAll(s, "'", `'\''`) + "'"
}

// underPod: pid or any ancestor was started from the cryopod executable (a pod).
func underPod(t procs.Table, pid int) bool {
	for p := range t.Ancestors(pid) {
		// Pods re-exec as argv[0]=<agent>, so argv and comm lie; the executable file does not.
		if path, err := procs.ExecPath(p); err == nil && filepath.Base(path) == "cryopod" {
			return true
		}
	}
	return false
}

func evaluate(m mux, p pane, t procs.Table, self map[int]bool) Candidate {
	c := Candidate{Mux: m.name, Pane: p.id, PID: p.pid, Agent: p.name, Argv: p.argv}
	skip := func(s string) Candidate { c.Skip = s; return c }
	switch {
	case underPod(t, p.pid):
		return skip("already under a pod")
	case self[p.pid]:
		return skip("this is the session running cryopod")
	}
	bin, err := exec.LookPath(p.name)
	a := agents.New(p.name, bin, state.StateDir())
	if err != nil || a == nil {
		return skip("agent not supported or not on PATH")
	}
	var args []string
	if len(p.argv) > 1 {
		args = p.argv[1:]
	}
	info, err := findInfo(a, agents.PodView{Child: p.pid, ChildTree: t.Descendants(p.pid), Cwd: p.cwd,
		Started: procs.StartTime(t, p.pid), Args: args, Recorded: a.RecordedID(args)})
	switch {
	case errors.Is(err, agents.ErrAmbiguous):
		return skip("session id ambiguous: " + err.Error())
	case err != nil:
		return skip("session id unknown: " + err.Error())
	case info == nil:
		return skip("session id unknown")
	case info.Pinned && info.PinnedWhy != "":
		return skip(info.PinnedWhy)
	case info.Pinned:
		return skip("the agent holds something a restart would break")
	case info.BusyKnown && info.Busy:
		return skip("the agent is busy")
	}
	if idle := time.Since(info.Active); idle < minIdle {
		return skip("used " + pod.Ago(idle) + " ago")
	}
	if n := len(t.BusyShells(p.pid, bgMin)); n > 0 {
		return skip(fmt.Sprintf("%d background command(s) still running", n))
	}
	if n := len(t.AgentChildren(p.pid, agents.Names())); n > 0 {
		return skip(fmt.Sprintf("%d subagent(s) still running", n))
	}
	parts := a.ResumeArgv(p.name, args, *info)
	for i := range parts {
		parts[i] = shellQuote(parts[i])
	}
	c.Command = cryopodCmd() + " run " + strings.Join(parts, " ")
	if p.name == "claude" {
		scr, err := m.read(p.id)
		switch {
		case err != nil:
			return skip("cannot read the screen: " + err.Error())
		case !promptEmpty(scr):
			return skip("may have unsent text")
		}
	} else {
		c.Skip = Unverified
	}
	return c
}

// Find lists every agent pane in herdr and tmux, with a Skip reason for each one it must leave alone.
func Find() ([]Candidate, error) {
	t, err := procs.Snapshot()
	if err != nil {
		return nil, err
	}
	self := t.Ancestors(os.Getpid())
	var out []Candidate
	seen := map[int]bool{}
	for _, m := range muxes {
		if _, err := exec.LookPath(m.name); err != nil {
			continue
		}
		ps, err := m.panes(t)
		if err != nil {
			fmt.Fprintf(os.Stderr, "cryopod: %s: %v\n", m.name, err)
			continue
		}
		for _, p := range ps {
			if !seen[p.pid] {
				seen[p.pid] = true
				out = append(out, evaluate(m, p, t, self))
			}
		}
	}
	return out, nil
}

func alive(pid int) bool { return syscall.Kill(pid, 0) == nil }

// Apply stops the agent and types the command. If the agent does not exit it types nothing.
func Apply(c Candidate) error {
	if c.Command == "" || (c.Skip != "" && c.Skip != Unverified) {
		return fmt.Errorf("not adoptable: %s", c.Skip)
	}
	i := slices.IndexFunc(muxes, func(m mux) bool { return m.name == c.Mux })
	if i < 0 {
		return fmt.Errorf("unknown multiplexer %q", c.Mux)
	}
	m := muxes[i]
	if c.Agent == "claude" { // look again: the user may have typed since Find
		if scr, err := m.read(c.Pane); err != nil || !promptEmpty(scr) {
			return errors.New("may have unsent text")
		}
	}
	if err := syscall.Kill(c.PID, syscall.SIGTERM); err != nil {
		return fmt.Errorf("stop %d: %w", c.PID, err)
	}
	for end := time.Now().Add(exitWait); alive(c.PID); time.Sleep(50 * time.Millisecond) {
		if time.Now().After(end) {
			return fmt.Errorf("%s (pid %d) did not exit in %s; nothing was typed", c.Agent, c.PID, exitWait)
		}
	}
	return m.typ(c.Pane, " "+c.Command)
}

// Report prints what happens to each candidate and, unless dry, adopts the safe ones.
// It returns the exit code: 1 if any adoption failed.
func Report(cs []Candidate, dry, includeUnverified bool, w io.Writer) int {
	if len(cs) == 0 {
		fmt.Fprintln(w, "No agents found in herdr or tmux panes.")
		return 0
	}
	code := 0
	for _, c := range cs {
		who := fmt.Sprintf("  %s %s %s (pid %d)", c.Mux, c.Pane, c.Agent, c.PID)
		switch {
		case c.Skip != "" && !(c.Skip == Unverified && includeUnverified):
			fmt.Fprintf(w, "%s: skipped, %s\n", who, c.Skip)
		case dry:
			fmt.Fprintf(w, "%s: would adopt: %s\n", who, c.Command)
		default:
			if err := Apply(c); err != nil {
				fmt.Fprintf(w, "%s: failed, %v\n", who, err)
				code = 1
			} else {
				fmt.Fprintf(w, "%s: adopted\n", who)
			}
		}
	}
	return code
}
