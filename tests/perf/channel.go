package main

func produce(out chan int32) {
	for i := 0; i < 250000; i++ {
		out <- 1
	}
}

// 4 tasks send 250,000 messages each to one receiver.
func main() {
	messages := make(chan int32, 1024)
	for p := 0; p < 4; p++ {
		go produce(messages)
	}
	for total := int32(0); total < 1000000; {
		total += <-messages
	}
}
