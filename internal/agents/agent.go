// Package agents has one adapter per supported AI agent: it finds the pod's
// session, says whether the agent is busy, and builds the resume command.
package agents

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"time"

	"github.com/lncch/cryopod/internal/help"
)

var ErrAmbiguous = errors.New("ambiguous")

// PodView is what an adapter may know about the pod.
type PodView struct {
	Child     int
	ChildTree []int
	Cwd       string
	Started   time.Time
	Args      []string
	Recorded  string // session id the agent was told to resume, if any
	Home      string // overrides the agent's home folder
}

type Info struct {
	SID, Title string
	BusyKnown  bool
	Busy       bool
	Active     time.Time
	Empty      bool   // the session has no transcript yet, so there is nothing to resume
	Pinned     bool   // the agent holds something a freeze would break; Force does not skip it
	PinnedWhy  string // shown to the user when Pinned
}

type Agent interface {
	Name() string
	Home() string
	Interactive(args []string) bool
	RecordedID(args []string) string
	Find(p PodView) (*Info, error)
	ResumeArgv(name string, args []string, info Info) []string
}

func Names() []string { return []string{"claude", "codex", "gemini", "opencode"} }

// New returns nil for an unsupported agent name.
func New(name, bin, stateDir string) Agent {
	switch name {
	case "claude":
		return newClaude(bin, stateDir)
	case "codex":
		return newCodex(bin, stateDir)
	case "gemini":
		return newGemini(bin, stateDir)
	case "opencode":
		return newOpenCode(bin, stateDir)
	}
	return nil
}

// base holds what the four adapters share.
type base struct {
	name, bin         string
	drop, oneshot, ok map[string]bool
	keepPositionals   bool
	homeEnv, homeDef  string
	loadHelp          func(sub ...string) help.Help
}

func set(names ...string) map[string]bool {
	m := map[string]bool{}
	for _, n := range names {
		m[n] = true
	}
	return m
}

func newBase(name, bin, stateDir string) base {
	return base{
		name: name, bin: bin,
		oneshot:  set("-h", "--help", "-v", "--version", "-V"),
		ok:       set(),
		loadHelp: func(sub ...string) help.Help { return help.Load(stateDir, bin, sub...) },
	}
}

func (b *base) setLoad(f func(...string) help.Help) { b.loadHelp = f }
func (b *base) Name() string                        { return b.name }

func (b *base) Home() string {
	if b.homeEnv != "" {
		if v := os.Getenv(b.homeEnv); v != "" {
			return v
		}
	}
	if b.homeDef != "" {
		if h, err := os.UserHomeDir(); err == nil {
			return filepath.Join(h, b.homeDef)
		}
	}
	return ""
}

func (b *base) home(p PodView) string {
	if p.Home != "" {
		return p.Home
	}
	return b.Home()
}

func (b *base) Interactive(args []string) bool {
	for _, a := range args {
		n, _, _ := strings.Cut(a, "=")
		if b.oneshot[n] {
			return false
		}
	}
	h := b.loadHelp()
	pos := help.Positionals(args, h.Flags)
	return !(len(pos) > 0 && h.Cmds[pos[0]] && !b.ok[pos[0]])
}

func (b *base) RecordedID(args []string) string { return "" }

// pick takes the one session born after the pod started; with several it refuses to guess.
// A pod with a recorded session id keeps that one: a fresh session with another id may be a
// second pod's chat in the same folder, so pick refuses rather than resume the wrong chat.
func pick[T any](fresh []T, recorded *T, recordedID string, id func(T) string, what string) (*T, error) {
	if len(fresh) > 1 {
		return nil, fmt.Errorf("%w: %d %s sessions started in this folder since this pod started; cryopod will not guess which one is this pod's",
			ErrAmbiguous, len(fresh), what)
	}
	if recordedID != "" {
		if len(fresh) == 1 && id(fresh[0]) != recordedID {
			return nil, fmt.Errorf("%w: another %s session (%s) started in this folder since this pod resumed %s; cryopod will not guess which one is this pod's",
				ErrAmbiguous, what, id(fresh[0]), recordedID)
		}
		return recorded, nil
	}
	if len(fresh) == 1 {
		return &fresh[0], nil
	}
	return nil, nil
}

// slack lets a session count as new if it began just before the pod's clock started.
const slack = 2 * time.Second

var uuidRe = regexp.MustCompile(`^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$`)

func epochMs(ms float64) time.Time { return time.UnixMilli(int64(ms)) }
