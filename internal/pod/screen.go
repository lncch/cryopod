package pod

import (
	"fmt"
	"os"
	"regexp"
	"strings"
	"sync"
	"time"
)

// reset undoes modes an agent may have left on: alternate screen, hidden cursor, colors,
// mouse, bracketed paste, focus reporting, kitty keyboard, modifyOtherKeys.
const reset = "\x1b[?1049l\x1b[?25h\x1b[0m\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l" +
	"\x1b[?2004l\x1b[?1004l\x1b[<u\x1b[>4;0m"

const (
	focusOn  = "\x1b[?1004h"
	focusOff = "\x1b[?1004l"
	focusIn  = "\x1b[I"
	focusOut = "\x1b[O"
	clear    = "\x1b[2J\x1b[H"
)

// screen guards stdout. Agent output is written only while its generation is current,
// so a late read from a dead agent's PTY cannot draw over the frozen screen.
type screen struct {
	mu  sync.Mutex
	gen int
}

func (s *screen) agent(gen int, b []byte) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if gen == s.gen {
		os.Stdout.Write(b)
	}
}

func (s *screen) print(str string) {
	s.mu.Lock()
	defer s.mu.Unlock()
	os.Stdout.WriteString(str)
}

func (s *screen) setGen(g int) {
	s.mu.Lock()
	s.gen = g
	s.mu.Unlock()
}

// frozenScreen is drawn in raw mode, so lines end in \r\n.
func frozenScreen(title, agent string, mb int, at time.Time, focus bool) string {
	var b strings.Builder
	b.WriteString(reset + "\x1b]0;❄ " + title + "\x07" + clear)
	fmt.Fprintf(&b, "\r\n   ❄  %s   (%s)\r\n\r\n", title, agent)
	fmt.Fprintf(&b, "   Frozen at %s to free memory (about %d MB).\r\n", at.Format("Mon 15:04"), mb)
	b.WriteString("   Nothing is lost. The whole conversation is saved.\r\n\r\n")
	b.WriteString("   Press any key to thaw it.   (q: leave it closed)\r\n\r\n   ")
	if focus {
		b.WriteString(focusOn)
	}
	return b.String()
}

// printable drops control characters, so a session title cannot send terminal escapes.
func printable(s string) string {
	return strings.Map(func(r rune) rune {
		if r < 0x20 || (r >= 0x7f && r < 0xa0) {
			return -1
		}
		return r
	}, s)
}

var plainWord = regexp.MustCompile(`^[A-Za-z0-9_@%+=:,./-]+$`)

// ShellQuote joins argv so a POSIX shell reads it back unchanged.
func ShellQuote(argv []string) string {
	q := make([]string, len(argv))
	for i, a := range argv {
		if plainWord.MatchString(a) {
			q[i] = a
		} else {
			q[i] = "'" + strings.ReplaceAll(a, "'", `'"'"'`) + "'"
		}
	}
	return strings.Join(q, " ")
}
