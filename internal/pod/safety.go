package pod

import (
	"fmt"
	"time"

	"github.com/lncch/cryopod/internal/agents"
)

type SafetyInput struct {
	Info                *agents.Info
	FindErr             error
	Unsent              bool
	LastKey, LastOutput time.Time
	IdleFor             time.Duration
	BusyShells          []int
	AgentChildren       []int
	CallerIsDescendant  bool
	LoopPending         bool // a /loop or /schedule line was sent in this pod
	Force               bool
	Now                 time.Time
}

func latest(ts ...time.Time) time.Time {
	var m time.Time
	for _, t := range ts {
		if t.After(m) {
			m = t
		}
	}
	return m
}

// IdleRef is when the pod was last used. With a known busy flag, output does not count:
// a spinner or clock redraw is not use.
func IdleRef(in SafetyInput) time.Time {
	var active time.Time
	if in.Info != nil {
		active = in.Info.Active
	}
	if in.Info != nil && in.Info.BusyKnown {
		return latest(in.LastKey, active)
	}
	return latest(in.LastKey, in.LastOutput, active)
}

// Check returns why the pod must stay awake, or "" when it may freeze.
func Check(in SafetyInput) string {
	switch {
	case in.FindErr != nil:
		return "session id: " + in.FindErr.Error()
	case in.Info == nil:
		return "session id: not found"
	case in.CallerIsDescendant:
		return "this is the session running cryopod"
	case in.Unsent:
		return "unsent typed text"
	case len(in.BusyShells) > 0:
		return fmt.Sprintf("%d background command(s) still running", len(in.BusyShells))
	case len(in.AgentChildren) > 0:
		return fmt.Sprintf("%d subagent(s) still running", len(in.AgentChildren))
	case in.Info.Pinned && in.Info.PinnedWhy == "":
		return "the agent holds something a freeze would break"
	case in.Info.Pinned:
		return in.Info.PinnedWhy
	case in.LoopPending:
		return "a /loop or scheduled task may be pending"
	case in.Force:
		return ""
	case in.Info.BusyKnown && in.Info.Busy:
		return "the agent is busy"
	}
	if idle := in.Now.Sub(IdleRef(in)); idle < in.IdleFor {
		return "used " + Ago(idle) + " ago"
	}
	return ""
}

// Ago formats a duration the way list and refusals show it.
func Ago(d time.Duration) string {
	if d < time.Minute {
		return fmt.Sprintf("%d s", int(d/time.Second))
	}
	m := int(d / time.Minute)
	if m < 60 {
		return fmt.Sprintf("%d min", m)
	}
	return fmt.Sprintf("%d h %d min", m/60, m%60)
}
