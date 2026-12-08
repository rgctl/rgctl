package main

var Ran bool

type I interface {
	M()
	Tag()
}
type Leaf struct{}

func (Leaf) M() { Ran = true }

type W struct {
	Left
	Right
}

func (W) Tag()   {}
func Invoke(i I) { i.M() }
func main()      { Invoke(W{}); println(Ran) }
