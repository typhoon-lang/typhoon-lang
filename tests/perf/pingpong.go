package main

import "os"

func echo(ping, pong chan int32) {
	for i := 0; i < 100000; i++ {
		pong <- <-ping + 1
	}
}

// Two tasks pass one number back and forth 100,000 times.
func main() {
	ping, pong := make(chan int32, 1), make(chan int32, 1)
	go echo(ping, pong)
	var value int32
	for i := 0; i < 100000; i++ {
		ping <- value
		value = <-pong
	}
	if value != 100000 {
		os.Exit(1)
	}
}
