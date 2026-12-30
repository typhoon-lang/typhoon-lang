package main

import "os"

// Counts the primes below 20,000,000 with a sieve built one element at a time.
func main() {
	composite := []bool{}
	for i := 0; i < 20000000; i++ {
		composite = append(composite, false)
	}
	primes := 0
	for n := 2; n < 20000000; n++ {
		if !composite[n] {
			primes++
			for m := n + n; m < 20000000; m += n {
				composite[m] = true
			}
		}
	}
	os.Exit(primes - 1270607)
}
