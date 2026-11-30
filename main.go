package main

import (
	"os"

	"github.com/lncch/cryopod/internal/cli"
)

func main() { os.Exit(cli.Main(os.Args[1:])) }
