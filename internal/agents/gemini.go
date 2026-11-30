package agents

import (
	"bufio"
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/lncch/cryopod/internal/help"
)

type gemini struct{ base }

func newGemini(bin, stateDir string) *gemini {
	b := newBase("gemini", bin, stateDir)
	b.drop = set("-r", "--resume", "--session-id", "--session-file", "-i", "--prompt-interactive")
	for _, f := range []string{"-p", "--prompt", "--list-sessions", "--delete-session", "-l", "--list-extensions"} {
		b.oneshot[f] = true
	}
	b.homeEnv, b.homeDef = "CRYOPOD_GEMINI_HOME", ".gemini"
	return &gemini{b}
}

func (g *gemini) Interactive(args []string) bool {
	if !g.base.Interactive(args) {
		return false
	}
	// A bare `gemini "question"` answers and exits.
	return len(help.Positionals(args, g.loadHelp().Flags)) == 0
}

func (g *gemini) RecordedID(args []string) string {
	for i, a := range args {
		name, val, _ := strings.Cut(a, "=")
		if name == "-r" || name == "--resume" || name == "--session-id" {
			if val == "" && i+1 < len(args) {
				val = args[i+1]
			}
			if uuidRe.MatchString(val) {
				return val
			}
		}
	}
	return ""
}

type geminiSession struct {
	sid           string
	start, active time.Time
}

func (g *gemini) Find(p PodView) (*Info, error) {
	home := g.home(p)
	roots, _ := filepath.Glob(filepath.Join(home, "tmp", "*", ".project_root"))
	var all []geminiSession
	for _, root := range roots {
		data, err := os.ReadFile(root)
		if err != nil || strings.TrimSpace(string(data)) != p.Cwd {
			continue
		}
		chats, _ := filepath.Glob(filepath.Join(filepath.Dir(root), "chats", "session-*.json*"))
		for _, path := range chats {
			var head struct {
				SessionID string `json:"sessionId"`
				StartTime string `json:"startTime"`
				Kind      string `json:"kind"`
			}
			if !readHead(path, &head) || head.SessionID == "" || (head.Kind != "" && head.Kind != "main") {
				continue
			}
			st, err := os.Stat(path)
			if err != nil {
				continue
			}
			start, _ := time.Parse(time.RFC3339, head.StartTime) // zero time on failure: never counts as new
			all = append(all, geminiSession{head.SessionID, start, st.ModTime()})
		}
	}
	var fresh []geminiSession
	var rec *geminiSession
	for i, s := range all {
		if !s.start.Before(p.Started.Add(-slack)) {
			fresh = append(fresh, s)
		}
		if p.Recorded != "" && rec == nil && s.sid == p.Recorded {
			rec = &all[i]
		}
	}
	s, err := pick(fresh, rec, p.Recorded, func(s geminiSession) string { return s.sid }, "gemini")
	if err != nil || s == nil {
		return nil, err
	}
	return &Info{SID: s.sid, Active: s.active}, nil
}

// readHead parses a .jsonl file's first line, or a .json file whole.
func readHead(path string, v any) bool {
	f, err := os.Open(path)
	if err != nil {
		return false
	}
	defer f.Close()
	if strings.HasSuffix(path, ".jsonl") {
		line, err := bufio.NewReaderSize(f, 1<<20).ReadBytes('\n')
		if err != nil && len(line) == 0 {
			return false
		}
		return json.Unmarshal(line, v) == nil
	}
	return json.NewDecoder(f).Decode(v) == nil
}

func (g *gemini) ResumeArgv(name string, args []string, info Info) []string {
	keep := help.Clean(args, g.loadHelp().Flags, g.drop, false)
	return append(append([]string{name}, keep...), "--resume", info.SID)
}
