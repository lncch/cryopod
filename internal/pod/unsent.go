package pod

import (
	"strings"
	"unicode/utf8"
)

// maxLine bounds the recorded line so a huge paste cannot grow memory.
const maxLine = 256

type uState int

const (
	sGround uState = iota
	sEsc
	sCSI
	sSS3   // ESC O: one more byte follows
	sOSC   // OSC/DCS/APC/PM/SOS string: ends at BEL or ESC \
	sOSCEs // saw ESC inside such a string
	sMouse // ESC [ M: three raw bytes follow
)

// Unsent tracks whether the user has typed text that was not yet sent.
// Feed it every raw stdin chunk. Split sequences parse like whole ones.
type Unsent struct {
	count     int  // printable runes typed since the last reset
	dirty     bool // unknown input may be in the prompt (Pending)
	lineDirty bool // the line text is unknown (TakeSent records "")
	oscN      int  // bytes seen in the current OSC/DCS
	line      []byte
	sent      []string
	st        uState
	seq       []byte // CSI parameter bytes
	skip      int    // mouse bytes left
}

// An open OSC/DCS counts as pending: a real Alt+] swallows later typing.
// So does an open CSI or mouse report: ESC [ 1 2 may be typed text the parser holds.
func (u *Unsent) Pending() bool {
	return u.count > 0 || u.dirty || u.st == sOSC || u.st == sOSCEs || u.st == sCSI || u.st == sMouse
}

// Reset clears the typed-text state. Lines already submitted stay in TakeSent.
func (u *Unsent) Reset() {
	u.count, u.dirty, u.lineDirty, u.line = 0, false, false, u.line[:0]
}

// TakeSent returns lines submitted with Enter since the last call.
// A line with an unknown escape in it is returned as "".
func (u *Unsent) TakeSent() []string {
	s := u.sent
	u.sent = nil
	return s
}

func (u *Unsent) enter() {
	if u.lineDirty {
		u.sent = append(u.sent, "")
	} else {
		u.sent = append(u.sent, string(u.line))
	}
	u.Reset()
}

func (u *Unsent) backspace() {
	if u.count > 0 {
		u.count--
	}
	if n := len(u.line); n > 0 {
		_, sz := utf8.DecodeLastRune(u.line)
		u.line = u.line[:n-sz]
	}
}

func (u *Unsent) Feed(b []byte) {
	for _, c := range b {
		switch u.st {
		case sGround:
			u.ground(c)
		case sEsc:
			switch c {
			case '[':
				u.st, u.seq = sCSI, u.seq[:0]
			case ']', 'P', '_', '^', 'X': // OSC, DCS, APC, PM, SOS: terminal replies that end at ST
				u.st, u.oscN = sOSC, 0
			case 'O':
				u.dirty, u.lineDirty, u.st = true, true, sSS3
			case 0x1b:
			default:
				u.st = sGround
				if c >= 0x20 && c < 0x7f { // Esc then a typed key, or Alt+key
					u.dirty = true
					u.ground(c)
				} else {
					u.ground(c)
				}
			}
		case sSS3:
			u.st = sGround
		case sOSC, sOSCEs:
			if u.oscN++; u.oscN > 512 || c == '\r' || c == '\n' || c == 0x03 {
				// not a real reply: a keystroke opened it. Leave and keep the byte's meaning.
				u.dirty, u.lineDirty, u.st = true, true, sGround
				u.ground(c)
				continue
			}
			if u.st == sOSCEs {
				if c == '\\' {
					u.st = sGround
				} else if c != 0x1b {
					u.st = sOSC
				}
			} else if c == 0x07 {
				u.st = sGround
			} else if c == 0x1b {
				u.st = sOSCEs
			}
		case sMouse:
			if u.skip--; u.skip == 0 {
				u.st = sGround
			}
		case sCSI:
			switch {
			case c == 0x1b:
				u.st = sEsc
			case c >= 0x20 && c <= 0x3f:
				if len(u.seq) < 64 {
					u.seq = append(u.seq, c)
				}
			case c >= 0x40 && c <= 0x7e:
				u.csi(c)
			default: // malformed: treat as unknown
				u.dirty, u.lineDirty, u.st = true, true, sGround
			}
		}
	}
}

func (u *Unsent) ground(c byte) {
	switch {
	case c == 0x1b:
		u.st = sEsc
	case c == '\r':
		u.enter()
	case c == 0x03 || c == 0x15:
		u.Reset()
	case c == 0x7f || c == 0x08:
		u.backspace()
	case c == 0x09 || c == 0x12 || c == 0x16 || c == 0x19: // tab, history, paste, yank: unseen text
		u.dirty, u.lineDirty = true, true
	case c >= 0x20 && c < 0x7f, c >= 0xc0, c == '\n': // Ctrl+J is a newline in the prompt
		u.count++
		u.add(c)
	case c >= 0x80 && c < 0xc0: // UTF-8 continuation: part of the same rune
		u.add(c)
	}
}

func (u *Unsent) add(c byte) {
	if len(u.line) < maxLine {
		u.line = append(u.line, c)
	}
}

func (u *Unsent) csi(final byte) {
	u.st = sGround
	p := string(u.seq)
	switch final {
	case 'y': // DECRPM reply ESC[?n;m$y
		if !strings.HasSuffix(p, "$") {
			u.dirty, u.lineDirty = true, true
		}
	case 'I', 'O', 'R', 't':
		if (final == 'I' || final == 'O') && p != "" {
			u.dirty, u.lineDirty = true, true
		}
	case 'M':
		if p == "" {
			u.st, u.skip = sMouse, 3
		} else if p[0] != '<' {
			u.dirty, u.lineDirty = true, true
		}
	case 'm':
		if p == "" || p[0] != '<' {
			u.dirty, u.lineDirty = true, true
		}
	case 'c':
		if p == "" || (p[0] != '?' && p[0] != '>') {
			u.dirty, u.lineDirty = true, true
		}
	case 'u':
		switch {
		case p == "13" || p == "13;1":
			u.enter()
		case p == "99;5":
			u.Reset()
		case p != "" && p[0] == '?':
		default:
			u.dirty, u.lineDirty = true, true
		}
	case '~':
		if p == "27;1;13" {
			u.enter()
		} else {
			u.dirty, u.lineDirty = true, true
		}
	default:
		u.dirty, u.lineDirty = true, true
	}
}
