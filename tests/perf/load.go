// load CONNECTIONS SECONDS: each connection sends 64 bytes and waits for them to
// come back, again and again. Prints: requests/s, then p50, p99 and the slowest
// in microseconds. The same client measures every server.
package main

import (
	"bytes"
	"fmt"
	"io"
	"net"
	"os"
	"sort"
	"strconv"
	"sync"
	"time"
)

const addr = "127.0.0.1:28480"

func client(c net.Conn, id int, until time.Time) (times []time.Duration) {
	defer c.Close()
	sent, got := make([]byte, 64), make([]byte, 64)
	for n := 0; time.Now().Before(until); n++ {
		for i := range sent {
			sent[i] = byte(id + n + i)
		}
		start := time.Now()
		c.SetDeadline(start.Add(5 * time.Second))
		if _, err := c.Write(sent); err != nil {
			fail(err)
		}
		if _, err := io.ReadFull(c, got); err != nil {
			fail(err)
		}
		times = append(times, time.Since(start))
		if !bytes.Equal(sent, got) {
			fail("the server sent back other bytes")
		}
	}
	return times
}

func fail(why any) {
	fmt.Fprintln(os.Stderr, why)
	os.Exit(1)
}

func main() {
	conns, _ := strconv.Atoi(os.Args[1])
	seconds, _ := strconv.ParseFloat(os.Args[2], 64)
	socks := make([]net.Conn, conns)
	for i := range socks {
		// The server may still be starting.
		for try := 0; ; try++ {
			c, err := net.Dial("tcp", addr)
			if err == nil {
				socks[i] = c
				break
			}
			if try == 200 {
				fail(err)
			}
			time.Sleep(10 * time.Millisecond)
		}
	}
	var wg sync.WaitGroup
	results := make([][]time.Duration, conns)
	start := time.Now()
	until := start.Add(time.Duration(seconds * float64(time.Second)))
	for i, c := range socks {
		wg.Add(1)
		go func() {
			defer wg.Done()
			results[i] = client(c, i, until)
		}()
	}
	wg.Wait()
	took := time.Since(start).Seconds()
	var all []time.Duration
	for _, r := range results {
		all = append(all, r...)
	}
	sort.Slice(all, func(a, b int) bool { return all[a] < all[b] })
	us := func(d time.Duration) float64 { return float64(d.Nanoseconds()) / 1000 }
	fmt.Printf("%.0f %.1f %.1f %.1f\n", float64(len(all))/took, us(all[len(all)/2]), us(all[len(all)*99/100]), us(all[len(all)-1]))
}
