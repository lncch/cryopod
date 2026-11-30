package pod

import (
	"errors"
	"testing"
	"time"

	"github.com/lncch/cryopod/internal/agents"
)

func TestCheck(t *testing.T) {
	now := time.Now()
	old := now.Add(-time.Hour)
	recent := now.Add(-2 * time.Minute)
	// bad fails every check; each step fixes one more, so the order is tested too.
	bad := func() SafetyInput {
		return SafetyInput{
			FindErr: errors.New("ambiguous: 2 sessions"), Info: nil,
			CallerIsDescendant: true, Unsent: true,
			BusyShells: []int{11, 12}, AgentChildren: []int{13},
			LoopPending: true,
			LastKey:     recent, IdleFor: 20 * time.Minute, Now: now,
		}
	}
	info := func() *agents.Info {
		return &agents.Info{SID: "s", BusyKnown: true, Busy: true, Active: old, Pinned: true, PinnedWhy: "Remote Control is on"}
	}
	steps := []struct {
		want string
		fix  func(*SafetyInput)
	}{
		{"session id: ambiguous: 2 sessions", func(in *SafetyInput) { in.FindErr = nil }},
		{"session id: not found", func(in *SafetyInput) { in.Info = info() }},
		{"this is the session running cryopod", func(in *SafetyInput) { in.CallerIsDescendant = false }},
		{"unsent typed text", func(in *SafetyInput) { in.Unsent = false }},
		{"2 background command(s) still running", func(in *SafetyInput) { in.BusyShells = nil }},
		{"1 subagent(s) still running", func(in *SafetyInput) { in.AgentChildren = nil }},
		{"Remote Control is on", func(in *SafetyInput) { in.Info.Pinned = false }},
		{"a /loop or scheduled task may be pending", func(in *SafetyInput) { in.LoopPending = false }},
		{"the agent is busy", func(in *SafetyInput) { in.Info.Busy = false }},
		{"used 2 min ago", func(in *SafetyInput) { in.LastKey = old }},
		{"", nil},
	}
	in := bad()
	for i, s := range steps {
		if got := Check(in); got != s.want {
			t.Fatalf("step %d: Check = %q, want %q", i, got, s.want)
		}
		if s.fix != nil {
			s.fix(&in)
		}
	}

	// Force skips busy and idle only.
	for i := range steps[:8] {
		in := bad()
		for _, s := range steps[:i] {
			s.fix(&in)
		}
		in.Force = true
		if got := Check(in); got != steps[i].want {
			t.Errorf("force step %d: Check = %q, want %q", i, got, steps[i].want)
		}
	}
	in = SafetyInput{Info: info(), LastKey: recent, IdleFor: 20 * time.Minute, Now: now, Force: true}
	in.Info.Pinned = false
	if got := Check(in); got != "" {
		t.Errorf("force with busy and recent key: Check = %q, want \"\"", got)
	}

	in = SafetyInput{Info: &agents.Info{SID: "s", Pinned: true}, Now: now, Force: true}
	if got := Check(in); got == "" {
		t.Error("Pinned without a reason must still refuse")
	}

	// Review Focus 3: with a known busy flag, fresh output (a spinner, a clock) does not count as use.
	idle := now.Add(-31 * time.Minute)
	in = SafetyInput{Info: &agents.Info{SID: "s", BusyKnown: true, Active: idle},
		LastKey: idle, LastOutput: now, IdleFor: 30 * time.Minute, Now: now}
	if got := Check(in); got != "" {
		t.Errorf("busy known, output now: Check = %q, want \"\"", got)
	}
	// Without a busy flag, output counts as activity.
	in.Info.BusyKnown = false
	if got := Check(in); got != "used 0 s ago" {
		t.Errorf("busy unknown, output now: Check = %q, want %q", got, "used 0 s ago")
	}
	// Active alone (a fresh transcript write) also counts.
	in = SafetyInput{Info: &agents.Info{SID: "s", BusyKnown: true, Active: now.Add(-5 * time.Minute)},
		LastKey: idle, IdleFor: 30 * time.Minute, Now: now}
	if got := Check(in); got != "used 5 min ago" {
		t.Errorf("recent transcript: Check = %q", got)
	}
}

func TestAgo(t *testing.T) {
	for d, want := range map[time.Duration]string{
		12 * time.Second: "12 s", 3 * time.Minute: "3 min", 125 * time.Minute: "2 h 5 min",
	} {
		if got := Ago(d); got != want {
			t.Errorf("Ago(%v) = %q, want %q", d, got, want)
		}
	}
}

func TestPrintableAndQuote(t *testing.T) {
	if got := printable("a\x1b]0;x\x07b\u009bc ❄"); got != "a]0;xbc ❄" {
		t.Errorf("printable = %q", got)
	}
	if got := ShellQuote([]string{"claude", "--model", "opus", "it's", "a b"}); got != `claude --model opus 'it'"'"'s' 'a b'` {
		t.Errorf("ShellQuote = %s", got)
	}
}
