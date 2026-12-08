package main

var Ran bool

type I interface {
	M()
	N()
	P()
	Tag()
}
type Leaf struct{}
type A struct{}
type B struct{ Deep }
type Deep struct{}

func (A) N()    {}
func (A) P()    {}
func (B) N()    {}
func (Deep) P() {}

func (Leaf) M() { Ran = true }

type W struct {
	Left
	Right
}

func (W) Tag()   {}
func Invoke(i I) { i.M(); i.N(); i.P() }
func main()      { Invoke(W{}); println(Ran) }
