package procs

import (
	"encoding/binary"
	"os/exec"
	"reflect"
	"testing"
	"time"
)

func buf(argc uint32, rest string) []byte {
	b := binary.NativeEndian.AppendUint32(nil, argc)
	return append(b, rest...)
}

func TestParseProcargs(t *testing.T) {
	pad := "\x00\x00\x00\x00\x00" // "/bin/sleep"+NUL = 11 bytes, padded to 16
	for name, c := range map[string]struct {
		in   []byte
		want []string
		err  bool
	}{
		"normal":       {buf(2, "/bin/sleep\x00"+pad+"sleep\x0030\x00ENV=1\x00"), []string{"sleep", "30"}, false},
		"empty argv0":  {buf(2, "/bin/sleep\x00"+pad+"\x0030\x00ENV=1\x00"), []string{"", "30"}, false},
		"huge argc":    {buf(0xFFFFFFFF, "/bin/sleep\x00"+pad+"a\x00b\x00"), []string{"a", "b"}, false},
		"short":        {[]byte{1, 0}, nil, true},
		"no final NUL": {buf(2, "/bin/sleep\x00"+pad+"a\x00b"), []string{"a", "b"}, false},
		"no path end":  {buf(1, "/bin/sleep"), nil, true},
	} {
		got, err := parseProcargs(c.in)
		if (err != nil) != c.err || !reflect.DeepEqual(got, c.want) {
			t.Errorf("%s: got %q err=%v want %q err=%v", name, got, err, c.want, c.err)
		}
	}
}

func TestArgvEmptyArgv0(t *testing.T) {
	c := exec.Command("/bin/sleep")
	c.Args = []string{"", "30"}
	if err := c.Start(); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { c.Process.Kill(); c.Wait() })
	time.Sleep(200 * time.Millisecond)
	got, err := Argv(c.Process.Pid)
	if err != nil || !reflect.DeepEqual(got, []string{"", "30"}) {
		t.Fatalf("got %q %v", got, err)
	}
}
