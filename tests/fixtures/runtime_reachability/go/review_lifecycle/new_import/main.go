package main

import "probe/wrap"

type I interface {
	M()
	Mark()
}

func Invoke(x I) { x.M() }
func main() {
	if v, ok := (any(wrap.W{})).(I); ok {
		Invoke(v)
	}
}
