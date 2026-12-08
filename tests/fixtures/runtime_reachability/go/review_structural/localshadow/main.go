package main

var Ran bool

type I interface {
	M()
	N()
}
type A struct{}

func (A) M() { Ran = true }

type B struct{}

func (B) N() {}

type W struct{ A }

func main() {
	type W struct {
		A
		B
	}
	var v I = W{}
	v.M()
	println(Ran)
}
