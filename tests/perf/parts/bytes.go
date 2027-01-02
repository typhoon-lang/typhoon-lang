package main

import (
	"os"
	"strings"
)

func main() {
	var b strings.Builder
	for i := 0; i < 20000000; i++ {
		b.WriteByte(byte(97 + i%26))
	}
	t := b.String()
	n := 0
	for p := 0; p < len(t); p++ {
		if t[p] == 97 {
			n++
		}
	}
	os.Exit(n - 769231)
}
