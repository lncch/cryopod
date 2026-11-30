package state

import (
	"bufio"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"path/filepath"
	"syscall"
	"time"
)

// readDeadline bounds reading the request only; handlers may run longer.
var readDeadline = 10 * time.Second

// ensureDir makes dir and checks it is ours, a real directory, and private.
func ensureDir(dir string) error {
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return err
	}
	fi, err := os.Lstat(dir)
	if err != nil {
		return err
	}
	st, ok := fi.Sys().(*syscall.Stat_t)
	if !fi.IsDir() || !ok || int(st.Uid) != os.Getuid() {
		return fmt.Errorf("%s: not a directory owned by this user", dir)
	}
	if fi.Mode().Perm()&0o077 != 0 {
		return os.Chmod(dir, 0o700)
	}
	return nil
}

type Request struct {
	Op     string `json:"op"` // freeze | check | thaw | status
	Force  bool   `json:"force"`
	Caller int    `json:"caller"`
	// MinIdleSeconds: freeze or check only if unused this long.
	MinIdleSeconds float64 `json:"min_idle_seconds"`
}

type Reply struct {
	OK    bool   `json:"ok"`
	Error string `json:"error"`
	Pod   Pod    `json:"pod"`
}

// Serve listens on the pod's socket; requests are handled one at a time.
func Serve(id int, handle func(Request) Reply) (stop func(), err error) {
	path := socketPath(id)
	if p, e := Load(id); e == nil && p.Socket != "" {
		path = p.Socket
	}
	if err := ensureDir(filepath.Dir(path)); err != nil {
		return nil, err
	}
	os.Remove(path)
	ln, err := net.Listen("unix", path)
	if err != nil {
		return nil, err
	}
	os.Chmod(path, 0o600)
	go func() {
		for {
			c, err := ln.Accept()
			if err != nil {
				if errors.Is(err, net.ErrClosed) {
					return
				}
				time.Sleep(50 * time.Millisecond)
				continue
			}
			serveConn(c, handle)
		}
	}()
	return func() { ln.Close(); os.Remove(path) }, nil
}

func serveConn(c net.Conn, handle func(Request) Reply) {
	defer c.Close()
	c.SetReadDeadline(time.Now().Add(readDeadline))
	var req Request
	line, err := bufio.NewReader(io.LimitReader(c, 64<<10)).ReadBytes('\n')
	if err == nil {
		err = json.Unmarshal(line, &req)
	}
	rep := Reply{Error: "bad request"}
	if err == nil {
		rep = handle(req)
	}
	b, _ := json.Marshal(rep)
	c.SetWriteDeadline(time.Now().Add(10 * time.Second))
	c.Write(append(b, '\n'))
}

func Call(id int, r Request, timeout time.Duration) (Reply, error) {
	var rep Reply
	path := socketPath(id)
	if p, err := Load(id); err == nil && p.Socket != "" {
		path = p.Socket
	}
	c, err := net.DialTimeout("unix", path, timeout)
	if err != nil {
		return rep, err
	}
	defer c.Close()
	c.SetDeadline(time.Now().Add(timeout))
	b, _ := json.Marshal(r)
	if _, err := c.Write(append(b, '\n')); err != nil {
		return rep, err
	}
	line, err := bufio.NewReader(c).ReadBytes('\n')
	if err != nil {
		return rep, err
	}
	return rep, json.Unmarshal(line, &rep)
}
