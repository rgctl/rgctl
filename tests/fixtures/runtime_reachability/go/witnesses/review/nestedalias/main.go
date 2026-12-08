package main

var Ran bool

type Twice = []byte
type I interface{ M(Twice) }
type W struct{}

func (W) M([]uint8) { Ran = true }
func Invoke(i I)    { i.M(nil) }
func main()         { Invoke(W{}); println(Ran) }
