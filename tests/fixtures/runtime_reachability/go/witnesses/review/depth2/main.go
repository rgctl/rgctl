package main

var ran int

type I interface {
	M()
	Mark()
}
type DeepBody struct{}

func (DeepBody) M() { ran = 1 }

type Deep struct{ DeepBody }
type Shallow struct{}
type W struct {
	Shallow
	Deep
}

func (W) Mark() {}

var _ I = W{}

func Invoke(v I) { v.M() }
func main()      { Invoke(W{}); println(ran) }
