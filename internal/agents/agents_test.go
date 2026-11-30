package agents

import (
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"reflect"
	"testing"
	"time"

	"database/sql"
	"github.com/lncch/cryopod/internal/help"
	_ "modernc.org/sqlite"
)

const claudeHelp = `Usage: claude [options] [command] [prompt]

Options:
  -c, --continue                        Continue the most recent conversation
  -p, --print                           Print response and exit
  -r, --resume [value]                  Resume a conversation by session ID or
                                        --resume <id> to pick the session)
  --model <model>                       Model for the current session
  --allowedTools, --allowed-tools <tools...>  Tools to allow

Commands:
  mcp                                   Configure and manage MCP servers
  plugin|plugins                        Manage plugins
`

const codexHelp = `Usage: codex [OPTIONS] [PROMPT]

Commands:
  exec        Run Codex non-interactively [aliases: e]
  resume      Resume a previous interactive session

Options:
  -c, --config <key=value>
          Override a configuration value
  -m, --model <MODEL>
          Model the agent should use
`

const geminiHelp = `Usage: gemini [options] [command]

Commands:
  gemini mcp    Manage MCP servers

Options:
  -m, --model <string>               Model
  -i, --prompt-interactive <string>  Execute the provided prompt and continue in interactive mode
  -r, --resume <string>              Resume a previous session
  -p, --prompt <string>              Prompt
`

const yargsHelp = `opencode [project]

Commands:
  opencode run [message..]     run opencode with a message
  opencode [project]           start opencode tui                    [default]

Options:
  -m, --model         model to use                                    [string]
  -c, --continue      continue the last session                      [boolean]
  -s, --session       session id to continue                          [string]
      --prompt        prompt to use                                   [string]
`

func fixture(a interface {
	setLoad(func(...string) help.Help)
}, text, prog string) {
	a.setLoad(func(sub ...string) help.Help {
		if len(sub) > 0 {
			return help.Parse("Options:\n  -m, --model <MODEL>  m\n", prog)
		}
		return help.Parse(text, prog)
	})
}

var now = time.Now()

func write(t *testing.T, path, body string) {
	t.Helper()
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte(body), 0o644); err != nil {
		t.Fatal(err)
	}
}

func js(v any) string { b, _ := json.Marshal(v); return string(b) }

func TestClaudeReadsItsPidFile(t *testing.T) {
	home := t.TempDir()
	write(t, filepath.Join(home, "sessions", "4242.json"), js(map[string]any{"pid": 4242, "sessionId": "s-1", "name": "chat", "status": "busy"}))
	write(t, filepath.Join(home, "projects", "x", "s-1.jsonl"), "")
	info, err := newClaude("claude", t.TempDir()).Find(PodView{Child: 4242, Home: home, Cwd: "/w", Started: now})
	if err != nil || info == nil {
		t.Fatal(info, err)
	}
	if info.SID != "s-1" || info.Title != "chat" || !info.BusyKnown || !info.Busy || info.Empty {
		t.Fatalf("%+v", info)
	}
}

func TestClaudeIdleAndEmptyTranscript(t *testing.T) {
	home := t.TempDir()
	write(t, filepath.Join(home, "sessions", "7.json"), js(map[string]any{"pid": 7, "sessionId": "s-2", "status": "idle"}))
	info, _ := newClaude("claude", t.TempDir()).Find(PodView{Child: 7, Home: home, Cwd: "/w", Started: now})
	if info == nil || !info.Empty || info.Busy || !info.BusyKnown {
		t.Fatalf("%+v", info)
	}
}

func TestClaudeRemoteControlPins(t *testing.T) {
	home := t.TempDir()
	write(t, filepath.Join(home, "sessions", "5.json"), js(map[string]any{"pid": 5, "sessionId": "s-4", "status": "idle", "bridgeSessionId": "session_01X"}))
	write(t, filepath.Join(home, "sessions", "6.json"), js(map[string]any{"pid": 6, "sessionId": "s-5", "status": "idle"}))
	c := newClaude("claude", t.TempDir())
	on, _ := c.Find(PodView{Child: 5, Home: home})
	off, _ := c.Find(PodView{Child: 6, Home: home})
	if !on.Pinned || on.PinnedWhy == "" || off.Pinned {
		t.Fatalf("%+v %+v", on, off)
	}
}

func TestClaudeFindsChildInTree(t *testing.T) {
	home := t.TempDir()
	write(t, filepath.Join(home, "sessions", "9.json"), js(map[string]any{"pid": 9, "sessionId": "s-3"}))
	info, _ := newClaude("claude", t.TempDir()).Find(PodView{Child: 5, ChildTree: []int{8, 9}, Home: home})
	if info == nil || info.SID != "s-3" {
		t.Fatalf("%+v", info)
	}
}

func codexDB(t *testing.T, rows [][]any) string {
	home := t.TempDir()
	db, err := sql.Open("sqlite", filepath.Join(home, "state_5.sqlite"))
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	if _, err := db.Exec(`CREATE TABLE threads (id TEXT, cwd TEXT, created_at INTEGER, updated_at INTEGER,
 created_at_ms INTEGER, updated_at_ms INTEGER, source TEXT, title TEXT, first_user_message TEXT, archived INTEGER)`); err != nil {
		t.Fatal(err)
	}
	for _, r := range rows {
		if _, err := db.Exec(`INSERT INTO threads VALUES (?,?,?,?,?,?,?,?,?,0)`, r...); err != nil {
			t.Fatal(err)
		}
	}
	return home
}

func TestCodexPicksSessionBornAfterStart(t *testing.T) {
	ms := now.UnixMilli()
	home := codexDB(t, [][]any{
		{"old", "/w", 0, 0, ms - 3600000, ms - 3600000, "cli", "old", ""},
		{"new", "/w", 0, 0, ms + 1000, ms + 5000, "cli", "", "hello there"},
		{"bot", "/w", 0, 0, ms + 2000, ms + 2000, "exec", "", ""},
		{"far", "/elsewhere", 0, 0, ms + 1000, ms + 1000, "cli", "", ""},
	})
	info, err := newCodex("codex", t.TempDir()).Find(PodView{Home: home, Cwd: "/w", Started: now})
	if err != nil || info == nil || info.SID != "new" || info.Title != "hello there" || info.BusyKnown {
		t.Fatal(info, err)
	}
}

func TestCodexRefusesToGuess(t *testing.T) {
	ms := now.UnixMilli()
	home := codexDB(t, [][]any{{"a", "/w", 0, 0, ms + 1000, ms, "cli", "", ""}, {"b", "/w", 0, 0, ms + 2000, ms, "cli", "", ""}})
	_, err := newCodex("codex", t.TempDir()).Find(PodView{Home: home, Cwd: "/w", Started: now})
	if !errors.Is(err, ErrAmbiguous) {
		t.Fatal(err)
	}
}

func TestCodexFallsBackToRecordedID(t *testing.T) {
	ms := now.UnixMilli()
	home := codexDB(t, [][]any{{"old", "/w", 0, 0, ms - 9000000, ms, "cli", "x", ""}})
	info, err := newCodex("codex", t.TempDir()).Find(PodView{Home: home, Cwd: "/w", Started: now, Recorded: "old"})
	if err != nil || info == nil || info.SID != "old" {
		t.Fatal(info, err)
	}
}

func TestGeminiReadsChatFilesForThisFolder(t *testing.T) {
	home := t.TempDir()
	start := now.Add(time.Second).UTC().Format("2006-01-02T15:04:05.000Z")
	for proj, cwd := range map[string]string{"p1": "/w", "p2": "/other"} {
		write(t, filepath.Join(home, "tmp", proj, ".project_root"), cwd)
	}
	write(t, filepath.Join(home, "tmp", "p1", "chats", "session-a.jsonl"), js(map[string]any{"sessionId": "g-1", "startTime": start, "kind": "main"})+"\n")
	write(t, filepath.Join(home, "tmp", "p2", "chats", "session-b.jsonl"), js(map[string]any{"sessionId": "g-2", "startTime": start, "kind": "main"})+"\n")
	info, err := newGemini("gemini", t.TempDir()).Find(PodView{Home: home, Cwd: "/w", Started: now})
	if err != nil || info == nil || info.SID != "g-1" {
		t.Fatal(info, err)
	}
}

func TestOpenCodeUsesSessionList(t *testing.T) {
	dir := t.TempDir()
	fake := filepath.Join(dir, "opencode")
	ms := now.UnixMilli()
	rows := []map[string]any{
		{"id": "ses_new", "title": "t", "created": ms + 500, "updated": ms + 900, "directory": dir},
		{"id": "ses_old", "title": "o", "created": ms - 999999, "updated": ms, "directory": dir},
	}
	write(t, fake, "#!/bin/sh\ncat <<'X'\n"+js(rows)+"\nX\n")
	os.Chmod(fake, 0o755)
	a := newOpenCode(fake, t.TempDir())
	fixture(a, yargsHelp, "opencode")
	info, err := a.Find(PodView{Cwd: dir, Started: now})
	if err != nil || info == nil || info.SID != "ses_new" {
		t.Fatal(info, err)
	}
}

func TestResumeArgv(t *testing.T) {
	cases := []struct {
		name string
		a    Agent
		text string
		args []string
		info Info
		want []string
	}{
		{"claude", newClaude("claude", ""), claudeHelp, []string{"--model", "opus", "fix it"}, Info{SID: "SID"},
			[]string{"claude", "--model", "opus", "--resume", "SID"}},
		{"claude empty", newClaude("claude", ""), claudeHelp, []string{"--model", "opus", "fix it"}, Info{SID: "SID", Empty: true},
			[]string{"claude", "--model", "opus"}},
		{"codex", newCodex("codex", ""), codexHelp, []string{"resume", "OLD", "-m", "gpt"}, Info{SID: "SID"},
			[]string{"codex", "resume", "SID", "-m", "gpt"}},
		{"gemini", newGemini("gemini", ""), geminiHelp, []string{"-i", "hello", "-m", "flash"}, Info{SID: "SID"},
			[]string{"gemini", "-m", "flash", "--resume", "SID"}},
		{"opencode", newOpenCode("opencode", ""), yargsHelp, []string{"myproj", "--prompt", "hi", "-m", "a/b"}, Info{SID: "SID"},
			[]string{"opencode", "myproj", "-m", "a/b", "-s", "SID"}},
	}
	for _, c := range cases {
		fixture(c.a.(interface {
			setLoad(func(...string) help.Help)
		}), c.text, c.name)
		got := c.a.ResumeArgv(c.a.Name(), c.args, c.info)
		if !reflect.DeepEqual(got, c.want) {
			t.Errorf("%s: got %v want %v", c.name, got, c.want)
		}
	}
}

func TestInteractiveAndRecorded(t *testing.T) {
	c := newClaude("claude", "")
	fixture(c, claudeHelp, "claude")
	if !c.Interactive([]string{"--model", "x", "hi"}) || c.Interactive([]string{"-p", "hi"}) || c.Interactive([]string{"mcp", "list"}) {
		t.Fatal("claude interactive")
	}
	g := newGemini("gemini", "")
	fixture(g, geminiHelp, "gemini")
	if g.Interactive([]string{"question"}) || !g.Interactive([]string{"-m", "x"}) {
		t.Fatal("gemini interactive")
	}
	if g.RecordedID([]string{"-r", "11111111-2222-3333-4444-555555555555"}) == "" || g.RecordedID([]string{"-r", "latest"}) != "" {
		t.Fatal("gemini recorded")
	}
	x := newCodex("codex", "")
	fixture(x, codexHelp, "codex")
	if x.RecordedID([]string{"resume", "OLD"}) != "OLD" || !x.Interactive([]string{"resume", "OLD"}) || x.Interactive([]string{"exec", "hi"}) {
		t.Fatal("codex")
	}
	if newOpenCode("opencode", "").RecordedID([]string{"--session=ses_1"}) != "ses_1" {
		t.Fatal("opencode recorded")
	}
	if New("nope", "x", "") != nil || len(Names()) != 4 {
		t.Fatal("registry")
	}
}

func geminiChat(t *testing.T, home, proj, cwd, file, sid string, start time.Time) {
	write(t, filepath.Join(home, "tmp", proj, ".project_root"), cwd)
	write(t, filepath.Join(home, "tmp", proj, "chats", file), js(map[string]any{"sessionId": sid, "startTime": start.UTC().Format("2006-01-02T15:04:05.000Z"), "kind": "main"})+"\n")
}

func TestGeminiIgnoresOldSessionAndFallsBackToRecorded(t *testing.T) {
	home := t.TempDir()
	geminiChat(t, home, "p1", "/w", "session-old.jsonl", "g-old", now.Add(-time.Hour))
	geminiChat(t, home, "p1", "/w", "session-new.jsonl", "g-new", now.Add(time.Second))
	g := newGemini("gemini", t.TempDir())
	info, err := g.Find(PodView{Home: home, Cwd: "/w", Started: now})
	if err != nil || info == nil || info.SID != "g-new" {
		t.Fatal(info, err)
	}
	// only the old one exists: not new, and not recorded -> nothing
	home2 := t.TempDir()
	geminiChat(t, home2, "p1", "/w", "session-old.jsonl", "g-old", now.Add(-time.Hour))
	if info, err := g.Find(PodView{Home: home2, Cwd: "/w", Started: now}); info != nil || err != nil {
		t.Fatal(info, err)
	}
	if info, _ := g.Find(PodView{Home: home2, Cwd: "/w", Started: now, Recorded: "g-old"}); info == nil || info.SID != "g-old" {
		t.Fatal(info)
	}
}

func TestGeminiAmbiguousAndMissingHome(t *testing.T) {
	home := t.TempDir()
	geminiChat(t, home, "p1", "/w", "session-a.jsonl", "g-a", now.Add(time.Second))
	geminiChat(t, home, "p1", "/w", "session-b.jsonl", "g-b", now.Add(2*time.Second))
	g := newGemini("gemini", t.TempDir())
	if _, err := g.Find(PodView{Home: home, Cwd: "/w", Started: now}); !errors.Is(err, ErrAmbiguous) {
		t.Fatal(err)
	}
	if info, err := g.Find(PodView{Home: filepath.Join(t.TempDir(), "none"), Cwd: "/w", Started: now}); info != nil || err != nil {
		t.Fatal(info, err)
	}
}

func fakeOpenCode(t *testing.T, rows []map[string]any) (*opencode, string) {
	dir := t.TempDir()
	fake := filepath.Join(dir, "opencode")
	write(t, fake, "#!/bin/sh\ncat <<'X'\n"+js(rows)+"\nX\n")
	os.Chmod(fake, 0o755)
	a := newOpenCode(fake, t.TempDir())
	fixture(a, yargsHelp, "opencode")
	return a, dir
}

func TestOpenCodeFiltersFolderAndAge(t *testing.T) {
	ms := now.UnixMilli()
	other := t.TempDir()
	a, dir := fakeOpenCode(t, []map[string]any{
		{"id": "ses_other", "created": ms + 500, "updated": ms + 900, "directory": other},
		{"id": "ses_old", "created": ms - 999999, "updated": ms, "directory": other},
	})
	// rows are in another folder only: nothing for this pod
	if info, err := a.Find(PodView{Cwd: dir, Started: now}); info != nil || err != nil {
		t.Fatal(info, err)
	}
	a, dir = fakeOpenCode(t, []map[string]any{{"id": "ses_old", "created": ms - 999999, "updated": ms}, {"id": "ses_x", "created": ms + 1, "directory": other}})
	if info, err := a.Find(PodView{Cwd: dir, Started: now}); info != nil || err != nil {
		t.Fatal(info, err)
	}
}

func TestOpenCodeIgnoresOldSessionInSameFolder(t *testing.T) {
	ms := now.UnixMilli()
	dir := t.TempDir()
	a, _ := fakeOpenCode(t, []map[string]any{{"id": "ses_old", "created": ms - 999999, "updated": ms, "directory": dir}})
	if info, err := a.Find(PodView{Cwd: dir, Started: now}); info != nil || err != nil {
		t.Fatal(info, err)
	}
	if info, _ := a.Find(PodView{Cwd: dir, Started: now, Recorded: "ses_old"}); info == nil || info.SID != "ses_old" {
		t.Fatal(info)
	}
}

func TestOpenCodeAmbiguousAndMissingBinary(t *testing.T) {
	ms := now.UnixMilli()
	dir := t.TempDir()
	a, _ := fakeOpenCode(t, []map[string]any{
		{"id": "a", "created": ms + 100, "directory": dir}, {"id": "b", "created": ms + 200, "directory": dir}})
	if _, err := a.Find(PodView{Cwd: dir, Started: now}); !errors.Is(err, ErrAmbiguous) {
		t.Fatal(err)
	}
	m := newOpenCode(filepath.Join(t.TempDir(), "missing"), t.TempDir())
	fixture(m, yargsHelp, "opencode")
	if info, err := m.Find(PodView{Cwd: dir, Started: now}); info != nil || err != nil {
		t.Fatal(info, err)
	}
}

// Pod A was thawed (Started = thaw time, Recorded = A's id); pod B then started in the same
// folder. A's next freeze must not take B's fresh session for its own.
func TestRecordedPodRefusesAnotherFreshSession(t *testing.T) {
	ms := now.UnixMilli()
	home := codexDB(t, [][]any{
		{"A", "/w", 0, 0, ms - 3600000, ms, "cli", "", ""},
		{"B", "/w", 0, 0, ms + 1000, ms + 1000, "cli", "", ""},
	})
	x := newCodex("codex", t.TempDir())
	if info, err := x.Find(PodView{Home: home, Cwd: "/w", Started: now, Recorded: "A"}); !errors.Is(err, ErrAmbiguous) {
		t.Fatalf("codex: %+v %v", info, err)
	}

	ghome := t.TempDir()
	geminiChat(t, ghome, "p1", "/w", "session-a.jsonl", "g-a", now.Add(-time.Hour))
	geminiChat(t, ghome, "p1", "/w", "session-b.jsonl", "g-b", now.Add(time.Second))
	if info, err := newGemini("gemini", t.TempDir()).Find(PodView{Home: ghome, Cwd: "/w", Started: now, Recorded: "g-a"}); !errors.Is(err, ErrAmbiguous) {
		t.Fatalf("gemini: %+v %v", info, err)
	}

	dir := t.TempDir()
	o, _ := fakeOpenCode(t, []map[string]any{
		{"id": "ses_a", "created": ms - 999999, "updated": ms, "directory": dir},
		{"id": "ses_b", "created": ms + 500, "updated": ms + 900, "directory": dir}})
	if info, err := o.Find(PodView{Cwd: dir, Started: now, Recorded: "ses_a"}); !errors.Is(err, ErrAmbiguous) {
		t.Fatalf("opencode: %+v %v", info, err)
	}
}

// The recorded session itself showing up as fresh (clock slack) is still this pod's.
func TestPickRecordedThatIsFresh(t *testing.T) {
	id := func(s string) string { return s }
	rec := "A"
	if got, err := pick([]string{"A"}, &rec, "A", id, "x"); err != nil || *got != "A" {
		t.Fatal(got, err)
	}
	if got, err := pick([]string{"B"}, &rec, "A", id, "x"); !errors.Is(err, ErrAmbiguous) {
		t.Fatal(got, err)
	}
	if got, err := pick([]string{"B"}, nil, "", id, "x"); err != nil || *got != "B" {
		t.Fatal(got, err)
	}
}

// No status field: busy state is unknown, so the quiet-output rule applies instead of "idle".
func TestClaudeMissingStatusIsUnknown(t *testing.T) {
	home := t.TempDir()
	write(t, filepath.Join(home, "sessions", "3.json"), js(map[string]any{"pid": 3, "sessionId": "s-6"}))
	info, _ := newClaude("claude", t.TempDir()).Find(PodView{Child: 3, Home: home})
	if info == nil || info.BusyKnown || info.Busy {
		t.Fatalf("%+v", info)
	}
}

// A pid file for another process must not lend its status or bridge to the matching one.
func TestClaudePidFilesDoNotLeak(t *testing.T) {
	home := t.TempDir()
	write(t, filepath.Join(home, "sessions", "8.json"), js(map[string]any{"pid": 999, "sessionId": "s-other", "status": "idle", "bridgeSessionId": "session_X", "name": "other"}))
	write(t, filepath.Join(home, "sessions", "9.json"), js(map[string]any{"pid": 9, "sessionId": "s-9"}))
	info, _ := newClaude("claude", t.TempDir()).Find(PodView{Child: 5, ChildTree: []int{8, 9}, Home: home})
	if info == nil || info.SID != "s-9" || info.Pinned || info.BusyKnown || info.Title != "" {
		t.Fatalf("%+v", info)
	}
}
