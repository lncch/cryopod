// Package pod runs an agent on a PTY behind the real terminal and freezes and thaws it.
package pod

import (
	"bytes"
	"fmt"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"strconv"
	"strings"
	"sync/atomic"
	"syscall"
	"time"

	"github.com/lncch/cryopod/internal/agents"
	"github.com/lncch/cryopod/internal/config"
	"github.com/lncch/cryopod/internal/procs"
	"github.com/lncch/cryopod/internal/state"
	"golang.org/x/term"
)

const (
	defaultMinIdle = 20 * time.Minute // what list judges by when auto-freeze is off
	readyQuiet     = 300 * time.Millisecond
	readyMax       = 5 * time.Second
	termWait       = 20 * time.Second       // CRYOPOD_TERM_WAIT overrides it in tests
	qQuiet         = 300 * time.Millisecond // q closes only if nothing follows it this soon
	hangupWait     = 10 * time.Second
	listRefresh    = 5 * time.Minute // with auto-freeze off, ticks only refresh list
)

func envDuration(key string, def time.Duration) time.Duration {
	if d, err := time.ParseDuration(os.Getenv(key)); err == nil && d > 0 {
		return d
	}
	return def
}

func envSeconds(key string, def time.Duration) time.Duration {
	if f, err := strconv.ParseFloat(os.Getenv(key), 64); err == nil && f >= 0 {
		return time.Duration(f * float64(time.Second))
	}
	return def
}

type ctlMsg struct {
	req   state.Request
	reply chan state.Reply
}

// loop holds all pod state. Only the goroutine running run() touches it.
type loop struct {
	a          agents.Agent
	name, bin  string
	cfg        config.Config
	p          state.Pod
	scr        screen
	cur        *proc // nil while frozen
	gen        int
	u          Unsent
	lastKey    time.Time
	lastOut    atomic.Int64
	loopPinned bool
	// after a thaw, keys wait until the agent is ready
	waking bool
	queue  []byte
	thawAt time.Time
	bgMin  time.Duration
	// frozen screen: q closes only after the screen is drawn and nothing follows it within qQuiet
	drawnAt time.Time
	qAt     time.Time // when a lone q arrived; zero when none waits
	qKey    byte
	// a freeze whose SIGTERM outlived termWait: if the agent exits within 2 x termWait of the
	// SIGTERM and the user sent it nothing meanwhile, the freeze finishes
	termWait time.Duration
	pending  *agents.Info
	pendMB   int
	pendAt   time.Time // when that SIGTERM was sent
	// tick checks read ps and the session store off the loop, so keys never wait on them
	facts      chan facts
	gathering  bool
	lastGather time.Time
}

// chunk is one stdin read and when it arrived.
type chunk struct {
	b  []byte
	at time.Time
}

// facts is what the safety checks read from outside the pod.
type facts struct {
	gen     int // the agent run it describes
	t       procs.Table
	info    *agents.Info
	findErr error
	err     error // the process table could not be read
}

// gather touches no loop state, so it can run on any goroutine.
func gather(a agents.Agent, p state.Pod, gen int) facts {
	t, err := procs.Snapshot()
	if err != nil {
		return facts{gen: gen, err: err}
	}
	info, findErr := a.Find(agents.PodView{Child: p.Child, ChildTree: t.Descendants(p.Child), Cwd: p.Cwd,
		Started: p.Started, Args: p.Args, Recorded: a.RecordedID(p.Args), Home: p.Home})
	return facts{gen, t, info, findErr, nil}
}

// Run is the pod: it owns the real terminal (raw mode) until the agent ends or the user quits.
func Run(a agents.Agent, name string, args []string, cfg config.Config) int {
	bin, err := exec.LookPath(name)
	if err != nil {
		fmt.Fprintf(os.Stderr, "cryopod: %s: command not found\n", name)
		return 127
	}
	cwd, err := os.Getwd()
	if err != nil {
		fmt.Fprintln(os.Stderr, "cryopod:", err)
		return 1
	}
	old, err := term.MakeRaw(0)
	if err != nil {
		fmt.Fprintln(os.Stderr, "cryopod: raw mode:", err)
		return 1
	}
	defer term.Restore(0, old) // also runs on a panic in the loop
	l := &loop{a: a, name: name, bin: bin, cfg: cfg, facts: make(chan facts, 1),
		bgMin:    envSeconds("CRYOPOD_BG_SECONDS", 15*time.Second),
		termWait: envDuration("CRYOPOD_TERM_WAIT", termWait),
		p:        state.Pod{ID: os.Getpid(), Agent: a.Name(), Bin: bin, Name: name, Cwd: cwd, Home: a.Home()}}
	defer state.Remove(l.p.ID)
	return l.run(args)
}

func (l *loop) save() { state.Save(l.p) }

func (l *loop) start(args []string) error {
	l.gen++
	p, err := startProc(l.bin, append([]string{l.name}, args...), l.p.Cwd, l.gen, &l.scr, &l.lastOut)
	if err != nil {
		return err
	}
	l.cur = p
	l.p.State, l.p.Child, l.p.Started, l.p.Args = "awake", p.cmd.Process.Pid, time.Now(), args
	l.p.SID, l.p.FrozenAt, l.p.Resume, l.p.WhyAwake, l.p.MB = "", time.Time{}, nil, "", 0
	l.pending = nil
	l.save()
	return nil
}

func (l *loop) run(args []string) int {
	sigs := make(chan os.Signal, 8)
	signal.Notify(sigs, syscall.SIGWINCH, syscall.SIGHUP, syscall.SIGTERM, syscall.SIGINT, syscall.SIGQUIT)
	defer signal.Stop(sigs)
	defer func() { // q or a signal while frozen: the shell must not get focus reports
		if l.cur == nil && l.cfg.WakeOnFocus {
			l.scr.print(focusOff)
		}
	}()
	if err := l.start(args); err != nil {
		fmt.Fprintf(os.Stderr, "cryopod: start %s: %v\r\n", l.name, err)
		return 1
	}
	done := make(chan struct{})
	defer close(done)
	ctl := make(chan ctlMsg)
	stop, err := state.Serve(l.p.ID, func(r state.Request) state.Reply {
		m := ctlMsg{r, make(chan state.Reply, 1)}
		select {
		case ctl <- m:
		case <-done:
			return state.Reply{Error: "the pod is closing"}
		}
		select {
		case rep := <-m.reply:
			return rep
		case <-done:
			return state.Reply{Error: "the pod is closing"}
		}
	})
	if err == nil {
		defer stop()
	} // without a socket the pod still works and auto-freezes; only outside commands fail

	in := make(chan chunk, 64)
	go func() {
		buf := make([]byte, 4096)
		for {
			n, err := os.Stdin.Read(buf)
			if n > 0 {
				in <- chunk{bytes.Clone(buf[:n]), time.Now()}
			}
			if err != nil {
				close(in)
				return
			}
		}
	}()
	tick := time.NewTicker(envDuration("CRYOPOD_TICK", 30*time.Second))
	defer tick.Stop()

	for {
		var exited chan struct{}
		if l.cur != nil {
			exited = l.cur.exited
		}
		var wake, quit <-chan time.Time
		if l.waking {
			wake = time.After(50 * time.Millisecond)
		}
		if !l.qAt.IsZero() {
			quit = time.After(time.Until(l.qAt.Add(qQuiet)))
		}
		select {
		case c, ok := <-in:
			if !ok { // the terminal is gone
				return l.hangup(syscall.SIGHUP)
			}
			l.key(c.b, c.at)
		case <-quit:
			l.scr.print("\r\n   Left closed. To open it later:\r\n     " + ShellQuote(l.p.Resume) + "\r\n\r\n")
			return 0
		case <-exited:
			if l.freezePending() { // the freeze's SIGTERM took longer than termWait
				l.finishFreeze(*l.pending, l.pendMB)
				continue
			}
			return l.agentExited()
		case s := <-sigs:
			switch s {
			case syscall.SIGWINCH:
				if l.cur != nil {
					l.cur.resize()
				}
			case syscall.SIGHUP, syscall.SIGTERM:
				return l.hangup(s.(syscall.Signal))
			} // SIGINT, SIGQUIT: ignored, so the terminal is never left raw
		case <-tick.C:
			l.tick()
		case f := <-l.facts:
			l.gathering = false
			l.tickFacts(f)
		case m := <-ctl:
			m.reply <- l.control(m.req)
		case <-wake:
			l.deliverWhenReady()
		}
	}
}

// key handles one stdin chunk that arrived at at.
func (l *loop) key(b []byte, at time.Time) {
	if l.cur == nil {
		focused := false
		if l.cfg.WakeOnFocus {
			focused = bytes.Contains(b, []byte(focusIn))
			b = bytes.ReplaceAll(bytes.ReplaceAll(b, []byte(focusIn), nil), []byte(focusOut), nil)
		}
		switch {
		case !focused && len(b) == 0:
		case !focused && l.qAt.IsZero() && (string(b) == "q" || string(b) == "Q") && at.After(l.drawnAt):
			l.qAt, l.qKey = at, b[0] // closes unless more keys follow within qQuiet
		default:
			if !l.qAt.IsZero() { // a waiting q is a wake key too, in order
				b = append([]byte{l.qKey}, b...)
			}
			l.thaw(b) // keys typed before the frozen screen was drawn are always wake keys
		}
		return
	}
	if l.waking {
		l.queue = append(l.queue, b...)
		return
	}
	l.send(b)
}

func (l *loop) send(b []byte) {
	l.u.Feed(b)
	for _, line := range l.u.TakeSent() {
		s := strings.TrimSpace(line)
		if strings.HasPrefix(s, "/loop") || strings.HasPrefix(s, "/schedule") {
			l.loopPinned = true // shortcut: never cleared; claude does not show when a loop ends
		}
	}
	l.lastKey = time.Now()
	l.pending = nil // the user is working in the agent: a later exit is theirs, not the freeze's
	l.cur.in <- b
}

// freezePending reports a freeze still waiting for the agent; it expires 2 x termWait after the SIGTERM.
func (l *loop) freezePending() bool {
	if l.pending != nil && time.Since(l.pendAt) >= 2*l.termWait {
		l.pending = nil
	}
	return l.pending != nil
}

// deliverWhenReady sends queued keys once the thawed agent's first output went quiet.
func (l *loop) deliverWhenReady() {
	out := time.Unix(0, l.lastOut.Load())
	now := time.Now()
	if !(out.After(l.thawAt) && now.Sub(out) >= readyQuiet) && now.Sub(l.thawAt) < readyMax {
		return
	}
	l.waking = false
	if len(l.queue) > 0 {
		l.send(l.queue)
	}
	l.queue = nil
}

func (l *loop) agentExited() int {
	l.cur.end(&l.scr)
	ws, _ := l.cur.cmd.ProcessState.Sys().(syscall.WaitStatus)
	if ws.Signaled() {
		return 128 + int(ws.Signal())
	}
	return l.cur.cmd.ProcessState.ExitCode()
}

func (l *loop) hangup(sig syscall.Signal) int {
	if c := l.cur; c != nil {
		c.cmd.Process.Signal(sig)
		select {
		case <-c.exited:
		case <-time.After(hangupWait):
		}
	}
	return 128 + int(sig)
}

// evaluate runs the safety checks on f and refreshes what list shows.
func (l *loop) evaluate(f facts, minIdle time.Duration, force bool, caller int) (string, *agents.Info) {
	if l.waking {
		return "the agent is starting", nil
	}
	if l.freezePending() {
		return "a freeze is waiting for the agent to exit", nil
	}
	if f.err != nil {
		return "cannot read the process table: " + f.err.Error(), nil
	}
	child, t := l.p.Child, f.t
	anc := map[int]bool{}
	if caller > 0 {
		anc = t.Ancestors(caller)
	}
	in := SafetyInput{Info: f.info, FindErr: f.findErr, Unsent: l.u.Pending(), LastKey: l.lastKey,
		LastOutput: time.Unix(0, l.lastOut.Load()), IdleFor: minIdle,
		BusyShells: t.BusyShells(child, l.bgMin), AgentChildren: t.AgentChildren(child, agents.Names()),
		CallerIsDescendant: anc[child] || anc[l.p.ID], LoopPending: l.loopPinned, Force: force, Now: time.Now()}
	why := Check(in)
	l.p.MB, l.p.IdleSince = t.TreeMB(child), IdleRef(in)
	if f.info != nil {
		l.p.SID, l.p.Title = f.info.SID, printable(f.info.Title)
	}
	return why, f.info
}

// freezeWith stops the agent if every check passes on f; it returns why not otherwise.
func (l *loop) freezeWith(f facts, minIdle time.Duration, force bool, caller int) string {
	why, info := l.evaluate(f, minIdle, force, caller)
	if why == "" {
		why = l.stopAgent(*info, l.p.MB)
	}
	if l.cur != nil {
		l.p.WhyAwake = why
		l.save()
	}
	return why
}

func (l *loop) stopAgent(info agents.Info, mb int) string {
	c := l.cur
	c.cmd.Process.Signal(syscall.SIGTERM) // agents save as they go; SIGTERM lets them finish
	sent := time.Now()
	select {
	case <-c.exited:
	case <-time.After(l.termWait):
		l.pending, l.pendMB, l.pendAt = &info, mb, sent // if it exits soon, the freeze finishes then
		return fmt.Sprintf("the agent did not exit within %g s, so it was left running", l.termWait.Seconds())
	}
	l.finishFreeze(info, mb)
	return ""
}

// finishFreeze runs once the agent exited after a freeze's SIGTERM.
func (l *loop) finishFreeze(info agents.Info, mb int) {
	l.cur.end(&l.scr)
	l.cur, l.pending = nil, nil
	title := printable(info.Title)
	if title == "" {
		title = filepath.Base(l.p.Cwd)
	}
	now := time.Now()
	l.p.State, l.p.SID, l.p.Title, l.p.MB, l.p.FrozenAt = "frozen", info.SID, title, mb, now
	l.p.Resume, l.p.WhyAwake, l.p.Child = l.a.ResumeArgv(l.name, l.p.Args, info), "", 0
	l.save()
	l.scr.print(frozenScreen(title, l.a.Name(), mb, now, l.cfg.WakeOnFocus))
	l.drawnAt = time.Now()
}

// thaw resumes the session; keys are delivered once the agent is ready.
func (l *loop) thaw(keys []byte) error {
	if l.cfg.WakeOnFocus {
		l.scr.print(focusOff)
	}
	l.qAt = time.Time{} // key thaws already put a waiting q in keys; a socket thaw drops it
	l.scr.print(clear)
	if err := l.start(l.p.Resume[1:]); err != nil {
		l.scr.print(fmt.Sprintf("\r\n   Could not start %s: %v\r\n   Press any key to try again.   (q: stay closed)\r\n\r\n   ", l.name, err))
		return err
	}
	l.u.Reset()
	l.lastKey, l.thawAt = time.Now(), time.Now() // a thaw counts as use
	l.waking, l.queue = true, keys
	return nil
}

// tick starts a check in the background; tickFacts acts on it in the loop.
func (l *loop) tick() {
	if l.cur == nil || l.waking || l.gathering {
		return
	}
	if l.cfg.IdleMinutes <= 0 && time.Since(l.lastGather) < listRefresh {
		return
	}
	l.gathering, l.lastGather = true, time.Now()
	a, p, gen := l.a, l.p, l.gen
	go func() { l.facts <- gather(a, p, gen) }()
}

func (l *loop) tickFacts(f facts) {
	if f.gen != l.gen || l.cur == nil {
		return // the agent changed meanwhile
	}
	if l.cfg.IdleMinutes > 0 {
		l.freezeWith(f, time.Duration(l.cfg.IdleMinutes*float64(time.Minute)), false, 0)
		return
	}
	l.p.WhyAwake, _ = l.evaluate(f, defaultMinIdle, false, 0)
	l.save()
}

func (l *loop) control(r state.Request) state.Reply {
	fail := func(why string) state.Reply { return state.Reply{Error: why, Pod: l.p} }
	minIdle := time.Duration(r.MinIdleSeconds * float64(time.Second))
	switch r.Op {
	case "status":
	case "check", "freeze":
		if l.cur == nil {
			return fail("already frozen")
		}
		f := gather(l.a, l.p, l.gen) // a manual freeze may block keys; it ends in a frozen screen anyway
		var why string
		if r.Op == "check" {
			why, _ = l.evaluate(f, minIdle, r.Force, r.Caller)
		} else {
			why = l.freezeWith(f, minIdle, r.Force, r.Caller)
		}
		if why != "" {
			return fail(why)
		}
	case "thaw":
		if l.cur != nil {
			return fail("not frozen")
		}
		if err := l.thaw(nil); err != nil {
			return fail("could not start the agent: " + err.Error())
		}
	default:
		return fail("unknown request " + r.Op)
	}
	return state.Reply{OK: true, Pod: l.p}
}
