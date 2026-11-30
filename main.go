package main

import (
	"fmt"
	"os"
)

const version = "0.2.0-dev"

func main() {
	if len(os.Args) > 1 && os.Args[1] == "version" {
		fmt.Println("cryopod " + version)
		return
	}
	fmt.Fprintln(os.Stderr, "usage: cryopod version")
	os.Exit(2)
}
