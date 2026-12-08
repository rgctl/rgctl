package main

var Ran bool

type I interface {
	M()
	Tag()
	N()
}
type A struct{}

func (B) N()     {}
func (A) M()     { Ran = true }
func Invoke(i I) { i.M(); i.N() }
func main()      { Invoke(W{}); println(Ran) }
