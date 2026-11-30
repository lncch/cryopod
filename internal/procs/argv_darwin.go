package procs

import (
	"bytes"
	"encoding/binary"
	"errors"

	"golang.org/x/sys/unix"
)

// Argv returns the exact argv of pid. Layout of kern.procargs2:
// int32 argc, exec path, NUL padding, then argc NUL-terminated strings.
func Argv(pid int) ([]string, error) {
	b, err := unix.SysctlRaw("kern.procargs2", pid)
	if err != nil {
		return nil, err
	}
	if len(b) < 4 {
		return nil, errors.New("procargs2 too short")
	}
	argc := int(binary.NativeEndian.Uint32(b))
	b = b[4:]
	i := bytes.IndexByte(b, 0)
	if i < 0 {
		return nil, errors.New("procargs2 malformed")
	}
	b = bytes.TrimLeft(b[i:], "\x00")
	out := make([]string, 0, argc)
	for len(out) < argc {
		i := bytes.IndexByte(b, 0)
		if i < 0 {
			i = len(b)
		}
		out = append(out, string(b[:i]))
		if i >= len(b) {
			break
		}
		b = b[i+1:]
	}
	return out, nil
}
