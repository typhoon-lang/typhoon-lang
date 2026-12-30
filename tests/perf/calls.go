package main

import "os"

func fib(n int32) int32 {
	if n < 2 {
		return n
	}
	return fib(n-1) + fib(n-2)
}

// 126 million function calls.
func main() { os.Exit(int(fib(38) - 39088169)) }
