package main

var Ran bool

type I interface{ M(struct{ A, B int }) }
type W struct{}

func (W) M(struct {
	A int
	B int
})               { Ran = true }
func Invoke(i I) { i.M(struct{ A, B int }{}) }
func main()      { Invoke(W{}); println(Ran) }
