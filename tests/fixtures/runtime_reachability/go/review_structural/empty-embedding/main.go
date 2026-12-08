package main

var Ran bool

type Empty interface{}
type I interface{ Empty }
type W struct{}

func (W) M()     { Ran = true }
func Invoke(i I) { i.(W).M() }
func main()      { Invoke(W{}); println(Ran) }
