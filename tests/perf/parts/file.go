package main

import "os"

func main() {
	b := make([]byte, 4096)
	for i := range b {
		b[i] = 97
	}
	f, _ := os.Create("prof-file.tmp")
	for i := 0; i < 50000; i++ {
		f.Write(b)
	}
	f.Seek(0, 0)
	t := 0
	for t < 204800000 {
		r := make([]byte, 4096)
		n, e := f.Read(r)
		if e != nil {
			os.Exit(4)
		}
		t += n
	}
	f.Close()
}
