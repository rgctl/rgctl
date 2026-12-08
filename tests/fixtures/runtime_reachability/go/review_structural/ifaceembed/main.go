package main

var Ran bool

type Reader interface{ Read() }
type I interface{ M(interface{ Reader }) }
type W struct{}

func (W) M(interface{ Read() }) { Ran = true }
func Invoke(i I)                { i.M(nil) }
func main()                     { Invoke(W{}); println(Ran) }
