package main

import "os"

type Node struct{ left, right []Node }

func mk(d int) []Node {
	if d == 0 {
		return []Node{}
	}
	return []Node{{mk(d - 1), mk(d - 1)}}
}
func count(t []Node) int {
	n := 0
	for _, x := range t {
		n += 1 + count(x.left) + count(x.right)
	}
	return n
}
func main() {
	n := 0
	for r := 0; r < 40; r++ {
		n += count(mk(16))
	}
	os.Exit(n - 40*65535)
}
