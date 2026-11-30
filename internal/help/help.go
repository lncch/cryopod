// Package help reads an agent's --help text to learn which flags take values.
package help

import (
	"context"
	"crypto/sha1"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"sort"
	"strings"
	"time"
)

type Kind string

const (
	Bool     Kind = "bool"
	Value    Kind = "value"
	Optional Kind = "optional"
	Many     Kind = "many"
)

type Help struct {
	Flags map[string]Kind
	Cmds  map[string]bool
}

var (
	flagRe     = regexp.MustCompile(`(?:^|[^\w-])(--?[A-Za-z0-9][\w-]*)`) // Go has no lookbehind
	cmdsHeadRe = regexp.MustCompile(`(?i)^(Commands|Subcommands)\s*:`)
	headingRe  = regexp.MustCompile(`^[A-Z][A-Za-z ]*:`)
	gapRe      = regexp.MustCompile(`\s{2,}`)
	cmdNameRe  = regexp.MustCompile(`^[a-z][\w|-]*$`)
	aliasRe    = regexp.MustCompile(`\[aliases?: ([^\]]+)\]`)
	valueTail  = regexp.MustCompile(`\[(string|number|choices)`)
)

// Parse reads --help text: the kind of each flag and the subcommand names.
func Parse(text, prog string) Help {
	h := Help{Flags: map[string]Kind{}, Cmds: map[string]bool{}}
	inCmds := false
	for _, line := range strings.Split(text, "\n") {
		s := strings.TrimSpace(line)
		if s == "" {
			continue
		}
		if cmdsHeadRe.MatchString(s) {
			inCmds = true
			continue
		}
		if headingRe.MatchString(s) {
			inCmds = false
		}
		if len(line)-len(strings.TrimLeft(line, " \t\r\n\v\f")) > 6 {
			continue // a wrapped description line, not a flag or a command
		}
		if strings.HasPrefix(s, "-") {
			head, tail := s, ""
			if loc := gapRe.FindStringIndex(s); loc != nil {
				head, tail = s[:loc[0]], s[loc[0]:]
			}
			names := head
			names, _, _ = strings.Cut(names, "<")
			names, _, _ = strings.Cut(names, "[")
			kind := Bool
			switch {
			case strings.Contains(head, "<"):
				kind = Value
				if strings.Contains(head, "...") {
					kind = Many
				}
			case strings.Contains(head, "["):
				kind = Optional
			case strings.Contains(tail, "[array]"):
				kind = Many
			case valueTail.MatchString(tail) && !strings.Contains(tail, "[boolean]"):
				kind = Value
			}
			for _, m := range flagRe.FindAllStringSubmatch(names, -1) {
				if _, ok := h.Flags[m[1]]; !ok {
					h.Flags[m[1]] = kind
				}
			}
		} else if inCmds && line != "" && strings.TrimLeft(line[:1], " \t\r\n\v\f") == "" {
			words := strings.Fields(s)
			if prog != "" && words[0] == prog {
				words = words[1:]
			}
			if len(words) > 0 && cmdNameRe.MatchString(words[0]) {
				for _, c := range strings.Split(words[0], "|") {
					h.Cmds[c] = true
				}
				if m := aliasRe.FindStringSubmatch(s); m != nil {
					for _, a := range strings.Split(m[1], ",") {
						h.Cmds[strings.TrimSpace(a)] = true
					}
				}
			}
		}
	}
	return h
}

func flagName(a string) string { n, _, _ := strings.Cut(a, "="); return n }

// Positionals returns the words that are not flags or flag values.
func Positionals(args []string, flags map[string]Kind) []string {
	out := []string{}
	for i := 0; i < len(args); i++ {
		a := args[i]
		if a == "--" {
			out = append(out, args[i+1:]...)
			break
		}
		if strings.HasPrefix(a, "-") && len(a) > 1 {
			if !strings.Contains(a, "=") {
				switch flags[flagName(a)] {
				case Value:
					i++
				case Many:
					for i+1 < len(args) && !strings.HasPrefix(args[i+1], "-") {
						i++
					}
				}
			}
		} else {
			out = append(out, a)
		}
	}
	return out
}

// Clean returns the flags to start the agent with again: it drops the flags in drop
// and the first prompt. A prompt must never be kept, or thawing would send it twice,
// so a flag whose value is optional never takes the next word with it.
func Clean(args []string, flags map[string]Kind, drop map[string]bool, keepPositionals bool) []string {
	out := []string{}
	for i := 0; i < len(args); i++ {
		a := args[i]
		if a == "--" {
			break
		}
		if strings.HasPrefix(a, "-") && len(a) > 1 {
			name := flagName(a)
			take := []string{a}
			if !strings.Contains(a, "=") {
				switch kind := flags[name]; {
				case kind == Value && i+1 < len(args):
					i++
					take = append(take, args[i])
				case kind == Many:
					for i+1 < len(args) && !strings.HasPrefix(args[i+1], "-") {
						i++
						take = append(take, args[i])
					}
				case kind == Optional && drop[name] && i+1 < len(args) && !strings.HasPrefix(args[i+1], "-"):
					i++
				}
			}
			if !drop[name] {
				out = append(out, take...)
			}
		} else if keepPositionals {
			out = append(out, a)
		}
	}
	return out
}

type cached struct {
	Flags map[string]Kind `json:"flags"`
	Cmds  []string        `json:"cmds"`
}

// Load runs `bin [sub...] --help` and parses it. The result is cached per binary version.
func Load(stateDir, bin string, sub ...string) Help {
	key := bin + strings.Join(sub, " ")
	if st, err := os.Stat(bin); err == nil {
		real, err := filepath.EvalSymlinks(bin)
		if err != nil {
			real = bin
		}
		key = fmt.Sprintf("%s|%d|%d|%s", real, st.ModTime().UnixNano(), st.Size(), strings.Join(sub, " "))
	}
	sum := sha1.Sum([]byte(key))
	path := filepath.Join(stateDir, "help", fmt.Sprintf("%x", sum)[:16]+".json")
	if data, err := os.ReadFile(path); err == nil {
		var c cached
		if json.Unmarshal(data, &c) == nil && c.Flags != nil {
			h := Help{Flags: c.Flags, Cmds: map[string]bool{}}
			for _, n := range c.Cmds {
				h.Cmds[n] = true
			}
			return h
		}
	}
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, bin, append(append([]string{}, sub...), "--help")...)
	cmd.Env = append(os.Environ(), "NO_COLOR=1")
	cmd.WaitDelay = time.Second
	text, err := cmd.CombinedOutput()
	if _, exited := err.(*exec.ExitError); ctx.Err() != nil || (err != nil && !exited) {
		return Help{Flags: map[string]Kind{}, Cmds: map[string]bool{}} // not cached; a non-zero exit still prints help
	}
	h := Parse(string(text), filepath.Base(bin))
	c := cached{Flags: h.Flags, Cmds: []string{}}
	for n := range h.Cmds {
		c.Cmds = append(c.Cmds, n)
	}
	sort.Strings(c.Cmds)
	if data, err := json.Marshal(c); err == nil && os.MkdirAll(filepath.Dir(path), 0o755) == nil {
		_ = os.WriteFile(path, data, 0o644)
	}
	return h
}
