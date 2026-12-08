package main

var Ran bool

type I interface{ M((int)) }
type W struct{}

func (W) M(int)  { Ran = true }
func Invoke(i I) { i.M(4) }
func main()      { Invoke(W{}); println(Ran) }
