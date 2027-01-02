package main

import "os"

type Shape interface{ area() int32 }
type A struct{ k int32 }
type B struct{ k int32 }

//go:noinline
func (a A) area() int32 { return a.k }

//go:noinline
func (b B) area() int32 { return b.k + 1 }

//go:noinline
func run(f func(int32) int32, n int) int32 {
	t := int32(0)
	for i := 0; i < n; i++ {
		t = f(t)
	}
	return t
}
func main() {
	xs := []Shape{A{1}, B{1}}
	t := int32(0)
	for i := 0; i < 5000000; i++ {
		for _, x := range xs {
			t += x.area()
		}
	}
	add := int32(1)
	t += run(func(x int32) int32 { return x + add }, 10000000)
	os.Exit(int(t - 25000000))
}
