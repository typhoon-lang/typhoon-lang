package main

import (
	"os"
	"strconv"
)

func main() {
	total := 0
	for i := 0; i < 2000000; i++ {
		s := "item " + strconv.Itoa(i) + " of " + strconv.Itoa(total)
		total += len(s)
	}
	if total > 0 {
		os.Exit(0)
	}
	os.Exit(1)
}
