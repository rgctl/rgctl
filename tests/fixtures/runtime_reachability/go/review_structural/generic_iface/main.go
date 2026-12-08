package main

var Ran bool

type I[T any] interface{ M(T) }
type W struct{}

func (W) M(int)       { Ran = true }
func Invoke(i I[int]) { i.M(0) }
func main()           { Invoke(W{}); println(Ran) }
