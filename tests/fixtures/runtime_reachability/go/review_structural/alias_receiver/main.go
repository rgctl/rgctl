package main

var Ran bool

type W struct{}
type Alias = W
type I interface{ M() }

func (Alias) M() { Ran = true }
func Invoke(i I) { i.M() }
func main()      { Invoke(W{}); println(Ran) }
