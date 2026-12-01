// Command readpod decodes a pod file with the v0.2.1 state.Pod type and prints it back as JSON.
// It copies the type instead of importing the root module, so the Rust tests can check that
// Go reads what Rust writes.
package main

import (
	"encoding/json"
	"fmt"
	"os"
	"time"
)

type Pod struct {
	ID        int       `json:"id"`
	Agent     string    `json:"agent"`
	Bin       string    `json:"bin"`
	Name      string    `json:"name"`
	Cwd       string    `json:"cwd"`
	Home      string    `json:"home"`
	TTY       string    `json:"tty"`
	Args      []string  `json:"args"`
	Child     int       `json:"child"`
	Started   time.Time `json:"started"`
	State     string    `json:"state"`
	SID       string    `json:"sid"`
	Title     string    `json:"title"`
	MB        int       `json:"mb"`
	FrozenAt  time.Time `json:"frozen_at"`
	Resume    []string  `json:"resume"`
	WhyAwake  string    `json:"why_awake"`
	Socket    string    `json:"socket"`
	IdleSince time.Time `json:"idle_since"`
}

func main() {
	if len(os.Args) != 2 {
		fmt.Fprintln(os.Stderr, "usage: readpod <pod.json>")
		os.Exit(2)
	}
	b, err := os.ReadFile(os.Args[1])
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	var p Pod
	if err := json.Unmarshal(b, &p); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	out, err := json.Marshal(p)
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	fmt.Println(string(out))
}
