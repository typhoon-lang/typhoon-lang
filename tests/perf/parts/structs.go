package main

import "os"

type P struct {
	x, y, v float64
	id      int32
}

//go:noinline
func step(p P) P { return P{p.x + p.v, p.y - p.v, p.v, p.id} }
func main() {
	ps := []P{}
	for i := 0; i < 1000; i++ {
		ps = append(ps, P{0, 0, 1, int32(i)})
	}
	for r := 0; r < 10000; r++ {
		for j := 0; j < 1000; j++ {
			ps[j] = step(ps[j])
		}
	}
	if ps[7].x != 10000 {
		os.Exit(2)
	}
}
