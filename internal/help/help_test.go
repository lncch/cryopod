package help

import (
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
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
  install [options] [target]            Install the native build. Use
                                        ` + "`claude install`" + ` to (requires a flag)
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

const yargsHelp = `opencode [project]

Commands:
  opencode run [message..]     run opencode with a message
  opencode [project]           start opencode tui                    [default]

Options:
  -m, --model         model to use                                    [string]
  -c, --continue      continue the last session                      [boolean]
  -s, --session       session id to continue                          [string]
      --cors          additional domains                [array] [default: []]
`

var claudeDrop = map[string]bool{"-r": true, "--resume": true, "-c": true, "--continue": true,
	"--session-id": true, "--fork-session": true, "--from-pr": true}
var openCodeDrop = map[string]bool{"-c": true, "--continue": true, "-s": true, "--session": true,
	"--fork": true, "--prompt": true}

func set(names ...string) map[string]bool {
	m := map[string]bool{}
	for _, n := range names {
		m[n] = true
	}
	return m
}

func eq(t *testing.T, got, want any) {
	t.Helper()
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("got %#v, want %#v", got, want)
	}
}

func TestCommanderStyle(t *testing.T) {
	h := Parse(claudeHelp, "claude")
	eq(t, h.Flags["-r"], Optional)
	eq(t, h.Flags["--model"], Value)
	eq(t, h.Flags["--allowed-tools"], Many)
	eq(t, h.Flags["-p"], Bool)
	eq(t, h.Cmds, set("mcp", "plugin", "plugins", "install"))
}

func TestClapStyle(t *testing.T) {
	h := Parse(codexHelp, "codex")
	eq(t, h.Flags["-m"], Value)
	eq(t, h.Flags["-c"], Value)
	eq(t, h.Cmds, set("exec", "e", "resume"))
}

func TestYargsStyle(t *testing.T) {
	h := Parse(yargsHelp, "opencode")
	eq(t, h.Flags["-m"], Value)
	eq(t, h.Flags["-c"], Bool)
	eq(t, h.Flags["--cors"], Many)
	eq(t, h.Cmds, set("run"))
}

func clean(args ...string) []string {
	return Clean(args, Parse(claudeHelp, "claude").Flags, claudeDrop, false)
}

func TestPromptNeverKept(t *testing.T) {
	eq(t, clean("fix the bug"), []string{})
	eq(t, clean("--model", "opus", "fix it"), []string{"--model", "opus"})
	eq(t, clean("--model", "opus", "--", "fix it"), []string{"--model", "opus"})
}

func TestResumeFlagsDropped(t *testing.T) {
	eq(t, clean("-r", "abc", "--model", "x"), []string{"--model", "x"})
	eq(t, clean("--resume=abc", "-c"), []string{})
}

func TestOptionalValueDoesNotSwallowPrompt(t *testing.T) {
	flags := Parse(claudeHelp, "claude").Flags
	flags["--debug"] = Optional
	eq(t, Clean([]string{"--debug", "do it"}, flags, claudeDrop, false), []string{"--debug"})
}

func TestUnknownFlagsKept(t *testing.T) {
	eq(t, clean("--dangerously-skip-permissions"), []string{"--dangerously-skip-permissions"})
}

func TestKeepPositionals(t *testing.T) {
	flags := Parse(yargsHelp, "opencode").Flags
	out := Clean([]string{"proj", "-s", "old", "-m", "a/b"}, flags, openCodeDrop, true)
	eq(t, out, []string{"proj", "-m", "a/b"})
}

func TestPositionals(t *testing.T) {
	flags := Parse(claudeHelp, "claude").Flags
	eq(t, Positionals([]string{"--model", "x", "hi", "--", "a", "b"}, flags), []string{"hi", "a", "b"})
	eq(t, Positionals([]string{"--allowed-tools", "A", "B", "-p", "go"}, flags), []string{"go"})
}

func TestLoadCaches(t *testing.T) {
	dir := t.TempDir()
	count := filepath.Join(dir, "count")
	bin := filepath.Join(dir, "fakeagent")
	script := "#!/bin/sh\necho x >> " + count + "\ncat <<'EOF'\n" + codexHelp + "EOF\n"
	if err := os.WriteFile(bin, []byte(script), 0o755); err != nil {
		t.Fatal(err)
	}
	state := filepath.Join(dir, "state")
	a := Load(state, bin)
	b := Load(state, bin)
	eq(t, a.Cmds, set("exec", "e", "resume"))
	eq(t, b, a)
	data, _ := os.ReadFile(count)
	if n := strings.Count(string(data), "x"); n != 1 {
		t.Fatalf("binary ran %d times, want 1", n)
	}
}
