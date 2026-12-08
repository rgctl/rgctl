package main

var Ran bool

type I interface{ M([1 + 1]byte) }
type W struct{}

func (W) M([2]byte) { Ran = true }
func Invoke(i I)    { i.M([2]byte{}) }
func main()         { Invoke(W{}); println(Ran) }
