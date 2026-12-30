package main

import "os"

// 100 rounds of starting 500 tasks and waiting for all of them.
func main() {
	done := make(chan int32, 500)
	var total int32
	for round := 0; round < 100; round++ {
		for i := 0; i < 500; i++ {
			go func() { done <- 1 }()
		}
		for i := 0; i < 500; i++ {
			total += <-done
		}
	}
	if total != 50000 {
		os.Exit(1)
	}
}
