package cli

import (
	"fmt"
	"os"

	"github.com/lncch/cryopod/internal/adopt"
)

func adoptCmd(args []string) int {
	dry, unverified := false, false
	for _, a := range args {
		switch a {
		case "--dry-run":
			dry = true
		case "--include-unverified":
			unverified = true
		default:
			fmt.Fprintln(os.Stderr, "usage: cryopod adopt [--dry-run] [--include-unverified]")
			return 2
		}
	}
	cs, err := adopt.Find()
	if err != nil {
		fmt.Fprintln(os.Stderr, "cryopod:", err)
		return 1
	}
	return adopt.Report(cs, dry, unverified, os.Stdout)
}
