package main

import "os"

func row(n int, k float64) []float64 {
	r := []float64{}
	for i := 0; i < n; i++ {
		r = append(r, k)
	}
	return r
}
func main() {
	n := 300
	a := [][]float64{}
	b := [][]float64{}
	for i := 0; i < n; i++ {
		a = append(a, row(n, 1))
		b = append(b, row(n, 2))
	}
	sum := 0.0
	for i := 0; i < n; i++ {
		ra := a[i]
		for j := 0; j < n; j++ {
			s := 0.0
			for k := 0; k < n; k++ {
				s += ra[k] * b[k][j]
			}
			sum += s
		}
	}
	if sum != 54000000 {
		os.Exit(2)
	}
}
