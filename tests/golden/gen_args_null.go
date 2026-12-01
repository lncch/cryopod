//go:build ignore

// Writes tests/fixtures/pods/args-null.json through the Go state.Save, the code path real pods use,
// with nil slices (a running pod writes "args":[] but older or partial pods have null).
// Needs the Go module of the v0.2.1 tag (removed from main in v0.3.0). Copy this file into a v0.2.1 checkout and run from its root:  go run tests/golden/gen_args_null.go tests/fixtures/pods/args-null.json
package main

import (
	"os"
	"path/filepath"
	"time"

	"github.com/lncch/cryopod/internal/state"
)

func main() {
	dir, err := os.MkdirTemp("", "genargsnull")
	if err != nil {
		panic(err)
	}
	defer os.RemoveAll(dir)
	os.Setenv("CRYOPOD_STATE", dir)
	// Nanoseconds and a non-UTC offset: the format Go writes for time.Now().
	started := time.Date(2026, 1, 1, 9, 0, 0, 123456789, time.FixedZone("", 3*3600))
	p := state.Pod{ID: 4242, Agent: "claude", Bin: "/fixture/bin/claude", Name: "claude", Cwd: "/fixture/work",
		Home: "/fixture/claude", State: "awake", Started: started, Socket: "/fixture/pods/4242.sock"}
	if err := state.Save(p); err != nil {
		panic(err)
	}
	b, err := os.ReadFile(filepath.Join(dir, "pods", "4242.json"))
	if err != nil {
		panic(err)
	}
	if err := os.WriteFile(os.Args[1], b, 0o644); err != nil {
		panic(err)
	}
}
