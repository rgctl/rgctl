package main

type Alias = [1 + 1]int
type I interface{ M(Alias) }
type W struct{}

var ran bool

func (W) M([1 + 1]int) { ran = true }
func Invoke(i I)       { var zero Alias; i.M(zero) }
func main()            { Invoke(W{}); println(ran) }
