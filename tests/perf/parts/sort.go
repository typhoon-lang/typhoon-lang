package main

import "os"

func main() {
	a := []int64{}
	seed := int64(42)
	for i := 0; i < 3000000; i++ {
		seed = (seed*1103515245 + 12345) % 2147483648
		a = append(a, seed)
	}
	stack := []int32{0, 2999999}
	top := 2
	for top > 0 {
		top -= 2
		lo, hi := stack[top], stack[top+1]
		if lo < hi {
			l, r := lo, hi
			p := a[(lo+hi)/2]
			for l <= r {
				for a[l] < p {
					l++
				}
				for a[r] > p {
					r--
				}
				if l <= r {
					a[l], a[r] = a[r], a[l]
					l++
					r--
				}
			}
			for top+4 > len(stack) {
				stack = append(stack, 0)
			}
			stack[top] = lo
			stack[top+1] = r
			stack[top+2] = l
			stack[top+3] = hi
			top += 4
		}
	}
	for i := 1; i < len(a); i++ {
		if a[i-1] > a[i] {
			os.Exit(2)
		}
	}
}
