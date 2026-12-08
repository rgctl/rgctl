package main

var ran int

type Contract interface {
	M()
	Mark()
}
type W struct {
	L
	R
}
type L struct{}
type R struct{}

func (W) Mark() {}

var _ Contract = W{}

func main() { var s Contract = W{}; s.M(); println(ran) }
