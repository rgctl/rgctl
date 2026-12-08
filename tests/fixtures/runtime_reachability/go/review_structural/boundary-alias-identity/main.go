package main

var Ran bool

type I interface{ M(Token) }
type W struct{}

func (W) M(int)  { Ran = true }
func Invoke(i I) { i.M(3) }
func main()      { Invoke(W{}); println(Ran) }
