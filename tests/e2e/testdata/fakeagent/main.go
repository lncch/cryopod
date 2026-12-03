// A fake `claude` for the e2e tests: it writes the session files the real one
// writes, logs its argv and every input chunk to $FAKE_LOG, and acts like a TUI (raw stdin).
package main

import (
	"crypto/rand"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"syscall"
	"time"

	"golang.org/x/term"
)

// The claude fixture from internal/help/help_test.go.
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
  install [options] [target]            Install the native build. Use
                                        ` + "`claude install`" + ` to (requires a flag)
`

var mu sync.Mutex

func logEntry(v map[string]any) {
	mu.Lock()
	defer mu.Unlock()
	f, err := os.OpenFile(os.Getenv("FAKE_LOG"), os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o600)
	if err != nil {
		return
	}
	b, _ := json.Marshal(v)
	f.Write(append(b, '\n'))
	f.Close()
}

func uuid() string {
	b := make([]byte, 16)
	rand.Read(b)
	return fmt.Sprintf("%x-%x-%x-%x-%x", b[0:4], b[4:6], b[6:8], b[8:10], b[10:])
}

func main() {
	args := os.Args[1:]
	if slices.Contains(args, "--help") {
		fmt.Print(claudeHelp)
		return
	}
	// As opencode: `session list` prints $FAKE_SESSIONS (a JSON file) and exits.
	if len(args) >= 2 && args[0] == "session" && args[1] == "list" {
		if b, err := os.ReadFile(os.Getenv("FAKE_SESSIONS")); err == nil {
			os.Stdout.Write(b)
		}
		return
	}
	home := os.Getenv("CLAUDE_CONFIG_DIR")
	sid := uuid()
	if i := slices.Index(args, "--resume"); i >= 0 && i+1 < len(args) {
		sid = args[i+1]
	}
	status := os.Getenv("FAKE_STATUS")
	if status == "" {
		status = "idle"
	}
	pid := os.Getpid()
	os.MkdirAll(filepath.Join(home, "sessions"), 0o700)
	os.MkdirAll(filepath.Join(home, "projects", "p"), 0o700)
	sess, _ := json.Marshal(map[string]any{"pid": pid, "sessionId": sid, "name": "fake chat", "status": status})
	os.WriteFile(filepath.Join(home, "sessions", fmt.Sprint(pid)+".json"), sess, 0o600)
	// As copilot: hold the in-use lock of the session --session-id names, as copilot does.
	if filepath.Base(os.Args[0]) == "copilot" {
		if i := slices.Index(args, "--session-id"); i >= 0 && i+1 < len(args) {
			dir := os.Getenv("COPILOT_HOME")
			if dir == "" {
				dir = filepath.Join(os.Getenv("HOME"), ".copilot")
			}
			dir = filepath.Join(dir, "session-state", args[i+1])
			os.MkdirAll(dir, 0o700)
			os.WriteFile(filepath.Join(dir, fmt.Sprintf("inuse.%d.lock", pid)), nil, 0o600)
		}
	}
	tr, _ := json.Marshal(map[string]any{"argv": args})
	if f, err := os.OpenFile(filepath.Join(home, "projects", "p", sid+".jsonl"), os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o600); err == nil {
		f.Write(append(tr, '\n'))
		f.Close()
	}
	var envKeys []string // names only: the e2e suite checks that no CRYOPOD_POD or inherited FAKE_* leaks in
	for _, kv := range os.Environ() {
		if k, _, _ := strings.Cut(kv, "="); strings.HasPrefix(k, "CRYOPOD_") || strings.HasPrefix(k, "FAKE_") {
			envKeys = append(envKeys, k)
		} else if strings.HasPrefix(k, "OPENCODE_") {
			envKeys = append(envKeys, kv) // a switch the pod sets: its value matters
		}
	}
	logEntry(map[string]any{"argv": args, "sid": sid, "pid": pid, "ppid": os.Getppid(), "env": envKeys})
	if slices.Contains(args, "-p") {
		fmt.Println("one-shot answer")
		return
	}
	// As gemini when its chat is gone: a resume fails at once.
	if os.Getenv("FAKE_FAIL_RESUME") == "1" && slices.Contains(args, "--resume") {
		fmt.Print("Error resuming session: No previous sessions found for this project.\r\n")
		os.Exit(42)
	}

	var bg *exec.Cmd
	var bgMu sync.Mutex
	if term.IsTerminal(0) {
		term.MakeRaw(0) // a TUI reads keys one by one; the PTY dies with us, so no restore
	}
	sigs := make(chan os.Signal, 4)
	signal.Notify(sigs, syscall.SIGTERM, syscall.SIGHUP, syscall.SIGWINCH)
	go func() {
		for s := range sigs {
			if s == syscall.SIGWINCH {
				w, h, _ := term.GetSize(0)
				logEntry(map[string]any{"winsize": []int{h, w}})
				continue
			}
			if d, err := time.ParseDuration(os.Getenv("FAKE_TERM_DELAY")); err == nil {
				time.Sleep(d) // a slow shutdown: the agent outlives the pod's SIGTERM wait
			}
			if f := os.Getenv("FAKE_RM_ON_TERM"); f != "" {
				os.Remove(f) // as gemini: a chat it judges not resumable is deleted on exit
			}
			bgMu.Lock()
			if bg != nil {
				bg.Process.Kill()
			}
			os.Exit(0)
		}
	}()
	fmt.Print("READY\r\n")

	buf := make([]byte, 4096)
	var acc strings.Builder
	for {
		n, err := os.Stdin.Read(buf)
		if n > 0 {
			in := string(buf[:n])
			if os.Getenv("FAKE_ECHO") == "1" { // lag test: echo only, no logging
				os.Stdout.Write(buf[:n])
				continue
			}
			logEntry(map[string]any{"input": in})
			acc.WriteString(in)
			if strings.Contains(acc.String(), "spawn-bg\r") {
				acc.Reset()
				// "; true" stops sh from exec'ing sleep, so a shell stays alive like a real background job
				c := exec.Command("sh", "-c", "sleep 120; true")
				bgMu.Lock()
				if c.Start() == nil {
					bg = c
				}
				bgMu.Unlock()
			}
		}
		if err != nil {
			bgMu.Lock()
			if bg != nil {
				bg.Process.Kill()
			}
			return
		}
	}
}
