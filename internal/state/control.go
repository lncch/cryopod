package state

import (
	"bufio"
	"encoding/json"
	"net"
	"os"
	"path/filepath"
	"time"
)

type Request struct {
	Op     string `json:"op"` // freeze | thaw | status
	Force  bool   `json:"force"`
	Caller int    `json:"caller"`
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
	if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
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
				return
			}
			serveConn(c, handle)
		}
	}()
	return func() { ln.Close(); os.Remove(path) }, nil
}

func serveConn(c net.Conn, handle func(Request) Reply) {
	defer c.Close()
	c.SetDeadline(time.Now().Add(10 * time.Second))
	var req Request
	line, err := bufio.NewReader(c).ReadBytes('\n')
	if err == nil {
		err = json.Unmarshal(line, &req)
	}
	rep := Reply{Error: "bad request"}
	if err == nil {
		rep = handle(req)
	}
	b, _ := json.Marshal(rep)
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
