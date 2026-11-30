package pod

import (
	"reflect"
	"testing"
)

var unsentCases = []struct {
	in   string
	want bool
}{
	{"abc", true},
	{"abc\r", false},
	{"ab\x7f\x7f", false},
	{"ab\x03", false},
	{"ab\x15", false},
	{"\x1b[A", true},
	{"\x1b[A\r", false},
	{"\x1b[I\x1b[O", false},
	{"\x1b[<0;10;5M\x1b[<0;10;5m", false},
	{"\x1b[M abc", true}, // mouse eats 3 bytes, then "c" counts
	{"\x1b[M   ", false},
	{"\x1b[12;40R", false},
	{"\x1b]11;rgb:0000/0000/0000\x1b\\", false},
	{"\x1b]0;title\x07", false},
	{"\x1bPq1\x1b\\", false},
	{"\x1b[?1u", false},
	{"\x1b[?62;4c\x1b[>0;1;2c", false},
	{"\x1b[8;24;80t", false},
	{"hi\x1b[13u", false},
	{"hi\x1b[13;1u", false},
	{"hi\x1b[27;1;13~", false},
	{"hi\x1b[99;5u", false},
	{"\x1b", false},
	{"\x1b[200~text\x1b[201~", true},
	{"é", true},
	{"é\x7f", false},
	{"abc\n", true},
	{"\x1b[?2004;2$y", false},
	{"\x1b[?1;2$y\x1b[1;2$y", false},
	{"\t", true},
	{"\x12", true},
	{"\x16", true},
	{"\x19", true},
	{"\x1b]abc", true},
	{"\x1b]abcxyz\r", false},
	{"\x1bPabc\x03", false},
	{"\x1b\r", false},
	{"\x1bx", true},
	{"\x1b[12", true},  // open CSI may hold typed digits
	{"\x1b[", true},    // open CSI
	{"\x1b[M a", true}, // open mouse report
	{ghosttyReplies, false},
	{ghosttyReplies + "hi", true},
	{"\x1b_Gi=31;OK" + "hi", true}, // unterminated APC: typing may be inside it
	{"\x1b_Gi=31;OK\rhi", true},    // \r leaves it, and the text after counts
	{"\x1b^pm\x1b\\\x1bXsos\x1b\\", false},
}

// Every stdin byte Ghostty 1.4 sent to an untouched Claude (live capture), kitty graphics APC included.
const ghosttyReplies = "\x1b[I\x1bP>|ghostty 1.4.0\x1b\\\x1b[?5u\x1b[?62;22;52c\x1b[?2026;2$y\x1b_Gi=31;OK\x1b\\\x1b[6;41;17t\x1b[?1016;2$y\x1b[?62;22;52c"

func TestGhosttyRepliesSendNothing(t *testing.T) {
	var whole, split Unsent
	whole.Feed([]byte(ghosttyReplies))
	for i := 0; i < len(ghosttyReplies); i++ {
		split.Feed([]byte{ghosttyReplies[i]})
	}
	for name, u := range map[string]*Unsent{"whole": &whole, "split": &split} {
		if u.Pending() || len(u.TakeSent()) != 0 {
			t.Errorf("%s: pending %v", name, u.Pending())
		}
	}
}

func TestUnsent(t *testing.T) {
	for _, c := range unsentCases {
		var u Unsent
		u.Feed([]byte(c.in))
		if got := u.Pending(); got != c.want {
			t.Errorf("%q: got %v want %v", c.in, got, c.want)
		}
	}
}

func TestUnsentSplitFeeds(t *testing.T) {
	for _, c := range unsentCases {
		var u Unsent
		for i := 0; i < len(c.in); i++ {
			u.Feed([]byte{c.in[i]})
		}
		if got := u.Pending(); got != c.want {
			t.Errorf("split %q: got %v want %v", c.in, got, c.want)
		}
	}
}

func TestUnsentReset(t *testing.T) {
	var u Unsent
	u.Feed([]byte("abc\x1b[A"))
	u.Reset()
	if u.Pending() {
		t.Fatal("pending after Reset")
	}
}

func TestSentLines(t *testing.T) {
	cases := []struct {
		in   string
		want []string
	}{
		{"/loop 5m check\r", []string{"/loop 5m check"}},
		{"ab\x7fc\r", []string{"ac"}},
		{"\x1b[Ax\r", []string{""}},
		{"abc\x03", nil},
		{"abc\x15", nil},
		{"hi\x1b[13u", []string{"hi"}},
		{"a\rb\r", []string{"a", "b"}},
		{"é\x7fx\r", []string{"x"}},
		{"\x1b/loop 5m x\r", []string{"/loop 5m x"}},
		{"ab\ncd\r", []string{"ab\ncd"}},
		{"\x1b]ab\rx\r", []string{"", "x"}},
		{"a\tb\r", []string{""}},
		{"\x1b[?1;2$y/x\r", []string{"/x"}},
		{"\x1b[I/loop\x1b[O\r", []string{"/loop"}},
	}
	for _, c := range cases {
		var u Unsent
		u.Feed([]byte(c.in))
		if got := u.TakeSent(); !reflect.DeepEqual(got, c.want) && !(len(got) == 0 && len(c.want) == 0) {
			t.Errorf("%q: got %q want %q", c.in, got, c.want)
		}
		if got := u.TakeSent(); len(got) != 0 {
			t.Errorf("%q: second TakeSent = %q", c.in, got)
		}
		var s Unsent
		for i := 0; i < len(c.in); i++ {
			s.Feed([]byte{c.in[i]})
		}
		if got := s.TakeSent(); !reflect.DeepEqual(got, c.want) && !(len(got) == 0 && len(c.want) == 0) {
			t.Errorf("split %q: got %q want %q", c.in, got, c.want)
		}
	}
}

func TestLineBounded(t *testing.T) {
	var u Unsent
	big := make([]byte, 100000)
	for i := range big {
		big[i] = 'a'
	}
	u.Feed(big)
	if len(u.line) > maxLine {
		t.Fatalf("line grew to %d", len(u.line))
	}
	u.Feed([]byte("\r"))
	if got := u.TakeSent(); len(got) != 1 || len(got[0]) != maxLine {
		t.Fatalf("bad sent line len")
	}
}

func TestOSCSwallowCapped(t *testing.T) {
	var u Unsent
	u.Feed([]byte("\x1b]abc"))
	u.Feed([]byte("xyz"))
	if !u.Pending() {
		t.Fatal("typing after open OSC must be pending")
	}
	u.Feed(make([]byte, 600))
	u.Feed([]byte("\x1b[A"))
	u.Reset()
	u.Feed([]byte("\x1b]"))
	u.Feed(append(make([]byte, 600), 'q'))
	u.Feed([]byte("\r"))
	if got := u.TakeSent(); len(got) != 1 {
		t.Fatalf("enter after capped OSC not recorded: %q", got)
	}
}

func TestEscThenTypeSplit(t *testing.T) {
	var u Unsent
	u.Feed([]byte("\x1b"))
	u.Feed([]byte("/loop 5m x\r"))
	if got := u.TakeSent(); len(got) != 1 || got[0] != "/loop 5m x" {
		t.Fatalf("got %q", got)
	}
}
