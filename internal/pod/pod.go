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
	termWait       = 20 * time.Second
	hangupWait     = 10 * time.Second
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
	waking  bool
	queue   []byte
	thawAt  time.Time
	bgMin   time.Duration
	closeIt bool // q on the frozen screen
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
	l := &loop{a: a, name: name, bin: bin, cfg: cfg,
		bgMin: envSeconds("CRYOPOD_BG_SECONDS", 15*time.Second),
		p:     state.Pod{ID: os.Getpid(), Agent: a.Name(), Bin: bin, Name: name, Cwd: cwd, Home: a.Home()}}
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
	l.save()
	return nil
}

func (l *loop) run(args []string) int {
	sigs := make(chan os.Signal, 8)
	signal.Notify(sigs, syscall.SIGWINCH, syscall.SIGHUP, syscall.SIGTERM, syscall.SIGINT, syscall.SIGQUIT)
	defer signal.Stop(sigs)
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

	in := make(chan []byte, 64)
	go func() {
		buf := make([]byte, 4096)
		for {
			n, err := os.Stdin.Read(buf)
			if n > 0 {
				in <- bytes.Clone(buf[:n])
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
		var wake <-chan time.Time
		if l.waking {
			wake = time.After(50 * time.Millisecond)
		}
		select {
		case b, ok := <-in:
			if !ok { // the terminal is gone
				return l.hangup(syscall.SIGHUP)
			}
			l.key(b)
			if l.closeIt {
				l.scr.print("\r\n   Left closed. To open it later:\r\n     " + ShellQuote(l.p.Resume) + "\r\n\r\n")
				return 0
			}
		case <-exited:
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
		case m := <-ctl:
			m.reply <- l.control(m.req)
		case <-wake:
			l.deliverWhenReady()
		}
	}
}

// key handles one stdin chunk.
func (l *loop) key(b []byte) {
	if l.cur == nil {
		focused := false
		if l.cfg.WakeOnFocus {
			focused = bytes.Contains(b, []byte(focusIn))
			b = bytes.ReplaceAll(bytes.ReplaceAll(b, []byte(focusIn), nil), []byte(focusOut), nil)
		}
		switch {
		case !focused && len(b) == 0:
		case !focused && (string(b) == "q" || string(b) == "Q"):
			l.closeIt = true
		default:
			l.thaw(b)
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
	l.cur.in <- b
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

// check runs the safety checks and refreshes what list shows.
func (l *loop) check(minIdle time.Duration, force bool, caller int) (string, *agents.Info, procs.Table) {
	if l.waking {
		return "the agent is starting", nil, nil
	}
	t, err := procs.Snapshot()
	if err != nil {
		return "cannot read the process table: " + err.Error(), nil, nil
	}
	child := l.p.Child
	info, findErr := l.a.Find(agents.PodView{Child: child, ChildTree: t.Descendants(child), Cwd: l.p.Cwd,
		Started: l.p.Started, Args: l.p.Args, Recorded: l.a.RecordedID(l.p.Args), Home: l.p.Home})
	anc := map[int]bool{}
	if caller > 0 {
		anc = t.Ancestors(caller)
	}
	in := SafetyInput{Info: info, FindErr: findErr, Unsent: l.u.Pending(), LastKey: l.lastKey,
		LastOutput: time.Unix(0, l.lastOut.Load()), IdleFor: minIdle,
		BusyShells: t.BusyShells(child, l.bgMin), AgentChildren: t.AgentChildren(child, agents.Names()),
		CallerIsDescendant: anc[child] || anc[l.p.ID], LoopPending: l.loopPinned, Force: force, Now: time.Now()}
	why := Check(in)
	l.p.MB, l.p.IdleSince = t.TreeMB(child), IdleRef(in)
	if info != nil {
		l.p.SID, l.p.Title = info.SID, printable(info.Title)
	}
	return why, info, t
}

// freeze stops the agent if every check passes; it returns why not otherwise.
func (l *loop) freeze(minIdle time.Duration, force bool, caller int) string {
	why, info, t := l.check(minIdle, force, caller)
	if why == "" {
		why = l.stopAgent(*info, t.TreeMB(l.p.Child))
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
	select {
	case <-c.exited:
	case <-time.After(termWait):
		return "the agent did not exit within 20 s, so it was left running"
	}
	c.end(&l.scr)
	l.cur = nil
	title := printable(info.Title)
	if title == "" {
		title = filepath.Base(l.p.Cwd)
	}
	now := time.Now()
	l.p.State, l.p.SID, l.p.Title, l.p.MB, l.p.FrozenAt = "frozen", info.SID, title, mb, now
	l.p.Resume, l.p.WhyAwake, l.p.Child = l.a.ResumeArgv(l.name, l.p.Args, info), "", 0
	l.save()
	l.scr.print(frozenScreen(title, l.a.Name(), mb, now, l.cfg.WakeOnFocus))
	return ""
}

// thaw resumes the session; keys are delivered once the agent is ready.
func (l *loop) thaw(keys []byte) error {
	if l.cfg.WakeOnFocus {
		l.scr.print(focusOff)
	}
	l.scr.print(clear)
	if err := l.start(l.p.Resume[1:]); err != nil {
		l.scr.print(fmt.Sprintf("\r\n   Could not start %s: %v\r\n   Press any key to try again.   (q: leave it closed)\r\n\r\n   ", l.name, err))
		return err
	}
	l.u.Reset()
	l.lastKey, l.thawAt = time.Now(), time.Now() // a thaw counts as use
	l.waking, l.queue = true, keys
	return nil
}

func (l *loop) tick() {
	if l.cur == nil || l.waking {
		return
	}
	if l.cfg.IdleMinutes > 0 {
		l.freeze(time.Duration(l.cfg.IdleMinutes*float64(time.Minute)), false, 0)
		return
	}
	l.p.WhyAwake, _, _ = l.check(defaultMinIdle, false, 0)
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
		var why string
		if r.Op == "check" {
			why, _, _ = l.check(minIdle, r.Force, r.Caller)
		} else {
			why = l.freeze(minIdle, r.Force, r.Caller)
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
