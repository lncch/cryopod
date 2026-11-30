package agents

import (
	"context"
	"encoding/json"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"time"

	"github.com/lncch/cryopod/internal/help"
)

type opencode struct{ base }

func newOpenCode(bin, stateDir string) *opencode {
	b := newBase("opencode", bin, stateDir)
	b.drop = set("-c", "--continue", "-s", "--session", "--fork", "--prompt")
	b.keepPositionals = true // opencode's positional is a project folder, not a prompt
	return &opencode{b}
}

func (o *opencode) RecordedID(args []string) string {
	for i, a := range args {
		name, val, _ := strings.Cut(a, "=")
		if name == "-s" || name == "--session" {
			if val == "" && i+1 < len(args) {
				val = args[i+1]
			}
			return val
		}
	}
	return ""
}

type ocSession struct {
	ID        string  `json:"id"`
	Title     string  `json:"title"`
	Directory string  `json:"directory"`
	Created   float64 `json:"created"`
	Updated   float64 `json:"updated"`
}

func (o *opencode) Find(p PodView) (*Info, error) {
	bin := o.bin
	if v := os.Getenv("CRYOPOD_OPENCODE_BIN"); v != "" {
		bin = v
	}
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, bin, "session", "list", "--format", "json", "-n", "50")
	cmd.Dir = p.Cwd
	out, err := cmd.Output()
	if err != nil {
		return nil, nil // opencode not runnable: no session to report
	}
	var rows []ocSession
	if len(strings.TrimSpace(string(out))) > 0 && json.Unmarshal(out, &rows) != nil {
		return nil, nil
	}
	where := p.Cwd
	if pos := help.Positionals(p.Args, o.loadHelp().Flags); len(pos) > 0 {
		where = pos[0]
		if !filepath.IsAbs(where) {
			where = filepath.Join(p.Cwd, where)
		}
		where = filepath.Clean(where)
	}
	start := float64(p.Started.UnixMilli() - slack.Milliseconds())
	var fresh []ocSession
	var rec *ocSession
	for i, s := range rows {
		if s.Directory == where && s.Created >= start {
			fresh = append(fresh, s)
		}
		if p.Recorded != "" && rec == nil && s.ID == p.Recorded {
			rec = &rows[i]
		}
	}
	s, err := pick(fresh, rec, p.Recorded, func(s ocSession) string { return s.ID }, "opencode")
	if err != nil || s == nil {
		return nil, err
	}
	return &Info{SID: s.ID, Title: s.Title, Active: epochMs(s.Updated)}, nil
}

func (o *opencode) ResumeArgv(name string, args []string, info Info) []string {
	keep := help.Clean(args, o.loadHelp().Flags, o.drop, true)
	return append(append([]string{name}, keep...), "-s", info.SID)
}
