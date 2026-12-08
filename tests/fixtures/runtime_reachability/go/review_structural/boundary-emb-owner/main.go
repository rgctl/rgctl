package main

var Ran bool

type I interface {
	M()
	Tag()
}
type A struct{}

func (A) M()     { Ran = true }
func Invoke(i I) { i.M() }
func main()      { Invoke(W{}); println(Ran) }
