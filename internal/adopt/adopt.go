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
	"strconv"
	"strings"
	"syscall"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/lncch/cryopod/internal/agents"
	"github.com/lncch/cryopod/internal/pod"
	"github.com/lncch/cryopod/internal/procs"
	"github.com/lncch/cryopod/internal/state"
)

// Unverified is the Skip text for agents whose screen cannot be checked; --include-unverified waives it.
const Unverified = "cannot check for unsent text"

// PlainTab is the Skip text of an agent in a plain terminal tab; Mux is "terminal" for these.
const PlainTab = "plain terminal tab: cannot type into it from outside"

// UnderPod is the Skip text of an agent that already runs in a pod.
const UnderPod = "already under a pod"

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
	Cwd       string // when known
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

// cryopodCmd is how the typed command starts: always the absolute path of this executable,
// because the pane's shell may not have cryopod on PATH (the agent would die and nothing would resume).
var cryopodCmd = absCryopod

func absCryopod() string {
	exe, err := os.Executable()
	if err != nil {
		return ""
	}
	if r, err := filepath.EvalSymlinks(exe); err == nil {
		exe = r
	}
	// Prefer the PATH entry (e.g. /opt/homebrew/bin/cryopod) when it is this same file: the
	// resolved path (a Cellar/<version> dir) disappears on `brew upgrade`.
	if lp, err := exec.LookPath("cryopod"); err == nil {
		if abs, err := filepath.Abs(lp); err == nil {
			if r, err := filepath.EvalSymlinks(abs); err == nil && r == exe {
				exe = abs
			}
		}
	}
	return shellQuote(exe)
}

var (
	anyPrompt = regexp.MustCompile(`^\s*[│|]?\s*❯`)
	ansiSeq   = regexp.MustCompile(`\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(\x07|\x1b\\)`)
)

func stripANSI(s string) string { return ansiSeq.ReplaceAllString(s, "") }

// emptyAfterPrompt: after the first ❯ of a raw (coloured) line, every visible character is
// whitespace (U+00A0 too) or drawn faint (SGR 2: Claude's suggested next prompt). A box edge
// (│ or |) is allowed only as the last visible character. Anything unparseable counts as typed text.
// With needPrompt false the line is a continuation line: it is judged whole, and a box edge may
// also open it.
func emptyAfterPrompt(raw string, needPrompt bool) bool {
	faint, seen, edge, started := false, !needPrompt, false, false
	for i := 0; i < len(raw); {
		if raw[i] == 0x1b {
			loc := ansiSeq.FindStringIndex(raw[i:])
			if loc == nil || loc[0] != 0 {
				return !seen // unknown escape: typed if after the prompt
			}
			seq := raw[i : i+loc[1]]
			i += loc[1]
			if seq[1] == '[' && seq[len(seq)-1] == 'm' {
				var ok bool
				if faint, ok = sgrFaint(seq[2:len(seq)-1], faint); !ok && seen {
					return false
				}
			}
			continue
		}
		r, n := utf8.DecodeRuneInString(raw[i:])
		i += n
		switch {
		case !seen:
			seen = r == '❯'
		case unicode.IsSpace(r):
		case edge:
			return false // something visible follows the edge: it was text
		case faint:
			started = true
		case r == '│' || r == '|':
			if needPrompt || started {
				edge = true
			}
			started = true
		default:
			return false
		}
	}
	return seen
}

// sgrFaint applies one SGR parameter list to the faint state; ok is false for a parameter it cannot read.
func sgrFaint(params string, faint bool) (bool, bool) {
	f := strings.Split(params, ";")
	for i := 0; i < len(f); i++ {
		if f[i] == "" {
			f[i] = "0"
		}
		n, err := strconv.Atoi(f[i])
		if err != nil {
			return faint, false
		}
		switch n {
		case 0, 22:
			faint = false
		case 2:
			faint = true
		case 38, 48, 58: // extended colour: skip its arguments (38;5;n or 38;2;r;g;b)
			if i+1 < len(f) && f[i+1] == "5" {
				i += 2
			} else {
				i += 4
			}
		}
	}
	return faint, true
}

func isBorder(l string) bool { return strings.HasPrefix(strings.TrimSpace(l), "───") }

// promptEmpty judges only the live input box: the last prompt line, inside the last pair of
// border lines when there are two. Scrollback prompt lines (past messages) are ignored.
// A permission dialog ("❯ 1. Yes") makes the last prompt line non-empty, so it skips.
func promptEmpty(screen string) bool {
	raw := strings.Split(screen, "\n")
	lines := make([]string, len(raw))
	for i, l := range raw {
		lines[i] = stripANSI(l)
	}
	var borders []int
	for i, l := range lines {
		if isBorder(l) {
			borders = append(borders, i)
		}
	}
	lo, hi := 0, len(lines)
	if n := len(borders); n >= 2 {
		lo, hi = borders[n-2], borders[n-1]
	}
	for i := hi - 1; i >= lo; i-- {
		if anyPrompt.MatchString(lines[i]) {
			// Shift+Enter text sits on lines below the prompt line, inside the box.
			for j := i + 1; j < hi; j++ {
				if !emptyAfterPrompt(raw[j], false) {
					return false
				}
			}
			return emptyAfterPrompt(raw[i], true)
		}
	}
	return false
}

var safeWord = regexp.MustCompile(`^[A-Za-z0-9_@%+=:,./-]+$`)

func shellQuote(s string) string {
	if safeWord.MatchString(s) {
		return s
	}
	return "'" + strings.ReplaceAll(s, "'", `'\''`) + "'"
}

// underPod: pid or any ancestor was started from the cryopod executable (a pod).
// Pods re-exec as argv[0]=<agent>, so argv and comm lie; the executable file does not.
// An unreadable executable is an error: the caller must not treat that as "not a pod".
func underPod(t procs.Table, pid int) (bool, error) {
	for p := range t.Ancestors(pid) {
		path, err := procs.ExecPath(p)
		if err != nil {
			// Pods run as the current user, so another user's process (login, launchd) cannot be one.
			// A pid missing from the table has no known owner: fail closed.
			if pr, ok := t[p]; ok && pr.UID != os.Getuid() {
				continue
			}
			return false, err
		}
		if filepath.Base(path) == "cryopod" {
			return true, nil
		}
	}
	return false, nil
}

func evaluate(m mux, p pane, t procs.Table, self map[int]bool) Candidate {
	c := Candidate{Mux: m.name, Pane: p.id, PID: p.pid, Agent: p.name, Argv: p.argv, Cwd: p.cwd}
	skip := func(s string) Candidate { c.Skip = s; return c }
	isPod, perr := underPod(t, p.pid)
	switch {
	case isPod:
		return skip(UnderPod)
	case perr != nil:
		return skip("cannot tell if it is under a pod")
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
	for _, x := range parts {
		if strings.IndexFunc(x, func(r rune) bool { return r < 0x20 || r == 0x7f }) >= 0 {
			return skip("arguments contain control characters")
		}
	}
	for i := range parts {
		parts[i] = shellQuote(parts[i])
	}
	bin0 := cryopodCmd()
	if bin0 == "" {
		return skip("cannot find the cryopod executable")
	}
	c.Command = bin0 + " run " + strings.Join(parts, " ")
	if m.read == nil {
		c.Skip = PlainTab
	} else if p.name == "claude" {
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
	out = append(out, plainTabs(t, self, seen)...)
	return out, nil
}

// plainTabs finds agent processes outside every herdr/tmux pane and outside pods. They cannot be
// typed into, so each is listed with the command to run after stopping it by hand.
func plainTabs(t procs.Table, self map[int]bool, seen map[int]bool) []Candidate {
	isAgent := func(p int) bool { return slices.Contains(agents.Names(), t[p].Comm) }
	var out []Candidate
	for pid := range t {
		if !isAgent(pid) || seen[pid] {
			continue
		}
		if inMuxOrAgent(t, pid) {
			continue
		}
		var argv []string
		if a, err := procs.Argv(pid); err == nil && len(a) > 0 {
			argv = append([]string{t[pid].Comm}, a[1:]...)
		} else {
			argv = []string{t[pid].Comm}
		}
		if c := evaluate(mux{name: "terminal"}, pane{"-", pid, t[pid].Comm, argv, cwdOf(pid)}, t, self); c.Skip != UnderPod {
			out = append(out, c) // a pod is named like its agent; it is not an agent to adopt
		}
	}
	slices.SortFunc(out, func(a, b Candidate) int { return a.PID - b.PID })
	return out
}

// inMuxOrAgent: pid sits under a tmux/herdr server (a pane) or under another agent (a subagent).
// A hook so tests can run from inside herdr and Claude themselves.
var inMuxOrAgent = func(t procs.Table, pid int) bool {
	for a := range t.Ancestors(pid) {
		c := t[a].Comm
		if (a != pid && slices.Contains(agents.Names(), c)) || strings.HasPrefix(c, "tmux") || strings.HasPrefix(c, "herdr") {
			return true
		}
	}
	return false
}

func cwdOf(pid int) string {
	out, err := exec.Command("lsof", "-a", "-d", "cwd", "-Fn", "-p", fmt.Sprint(pid)).Output()
	if err != nil {
		return ""
	}
	for _, l := range strings.Split(string(out), "\n") {
		if strings.HasPrefix(l, "n") {
			return l[1:]
		}
	}
	return ""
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
	// Look again right before the SIGTERM: since Find the agent may have turned busy, started a
	// background command or subagent, been used, or (claude) got typed text in its prompt.
	t, err := procs.Snapshot()
	if err != nil {
		return fmt.Errorf("cannot read the process table: %w", err)
	}
	now := evaluate(m, pane{c.Pane, c.PID, c.Agent, c.Argv, c.Cwd}, t, t.Ancestors(os.Getpid()))
	if now.Skip != "" && now.Skip != Unverified {
		return errors.New(now.Skip)
	}
	if now.Command != c.Command {
		return fmt.Errorf("the session changed since the check (now: %s)", now.Command)
	}
	if err := syscall.Kill(c.PID, syscall.SIGTERM); err != nil {
		return fmt.Errorf("stop %d: %w", c.PID, err)
	}
	for end := time.Now().Add(exitWait); alive(c.PID); time.Sleep(50 * time.Millisecond) {
		if time.Now().After(end) {
			return fmt.Errorf("%s (pid %d) did not exit in %s; nothing was typed", c.Agent, c.PID, exitWait)
		}
	}
	if err := m.typ(c.Pane, " "+c.Command); err != nil {
		return fmt.Errorf("agent stopped; type this yourself: %s  (%v)", c.Command, err)
	}
	return nil
}

// Report prints what happens to each candidate and, unless dry, adopts the safe ones.
// Plain terminal tabs are listed last with the command to run. It returns the exit code: 1 if any adoption failed.
func Report(cs []Candidate, dry, includeUnverified bool, w io.Writer) int {
	if len(cs) == 0 {
		fmt.Fprintln(w, "No agents found.")
		return 0
	}
	code := 0
	var plain []Candidate
	for _, c := range cs {
		who := fmt.Sprintf("  %s %s %s (pid %d)", c.Mux, c.Pane, c.Agent, c.PID)
		switch {
		case c.Mux == "terminal":
			plain = append(plain, c)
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
	if len(plain) > 0 {
		fmt.Fprintln(w, "Plain terminal tabs (cryopod cannot type into these; quit the agent, then run the command there):")
		for _, c := range plain {
			cwd := ""
			if c.Cwd != "" {
				cwd = ", in " + c.Cwd
			}
			switch c.Skip {
			case PlainTab, Unverified:
				fmt.Fprintf(w, "  %s (pid %d%s): %s\n", c.Agent, c.PID, cwd, c.Command)
			default:
				fmt.Fprintf(w, "  %s (pid %d%s): not safe now, %s\n", c.Agent, c.PID, cwd, c.Skip)
			}
		}
	}
	return code
}
