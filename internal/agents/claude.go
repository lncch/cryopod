package agents

import (
	"encoding/json"
	"os"
	"path/filepath"
	"strconv"
	"time"

	"github.com/lncch/cryopod/internal/help"
)

type claude struct{ base }

func newClaude(bin, stateDir string) *claude {
	b := newBase("claude", bin, stateDir)
	b.drop = set("-r", "--resume", "-c", "--continue", "--session-id", "--fork-session", "--from-pr")
	b.oneshot["-p"], b.oneshot["--print"] = true, true
	b.homeEnv, b.homeDef = "CLAUDE_CONFIG_DIR", ".claude"
	return &claude{b}
}

func (c *claude) Find(p PodView) (*Info, error) {
	home := c.home(p)
	var d struct {
		PID       int     `json:"pid"`
		SessionID string  `json:"sessionId"`
		Name      string  `json:"name"`
		Status    string  `json:"status"`
		UpdatedAt float64 `json:"updatedAt"`
		Bridge    string  `json:"bridgeSessionId"` // set while Remote Control is on
	}
	found := false
	for _, pid := range append([]int{p.Child}, p.ChildTree...) {
		data, err := os.ReadFile(filepath.Join(home, "sessions", strconv.Itoa(pid)+".json"))
		if err != nil {
			continue
		}
		d.PID, d.SessionID = 0, ""
		if json.Unmarshal(data, &d) == nil && d.PID == pid {
			found = true
			break
		}
	}
	if !found || d.SessionID == "" {
		return nil, nil
	}
	logs, _ := filepath.Glob(filepath.Join(home, "projects", "*", d.SessionID+".jsonl"))
	var active time.Time
	for _, l := range logs {
		if st, err := os.Stat(l); err == nil && st.ModTime().After(active) {
			active = st.ModTime()
		}
	}
	if len(logs) == 0 && d.UpdatedAt > 0 {
		active = epochMs(d.UpdatedAt)
	}
	status := d.Status
	if status == "" {
		status = "idle"
	}
	info := &Info{SID: d.SessionID, Title: d.Name, BusyKnown: true, Busy: status != "idle",
		Active: active, Empty: len(logs) == 0}
	if d.Bridge != "" {
		info.Pinned, info.PinnedWhy = true, "Remote Control is on (a phone or browser may be attached); run /remote-control and disconnect first"
	}
	return info, nil
}

func (c *claude) ResumeArgv(name string, args []string, info Info) []string {
	keep := help.Clean(args, c.loadHelp().Flags, c.drop, false)
	out := append([]string{name}, keep...)
	if !info.Empty {
		out = append(out, "--resume", info.SID)
	}
	return out
}
