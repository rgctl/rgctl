package main

var Ran bool

type I interface{ M(chan int) }
type W[T any] struct{}

func (W[T]) M(chan T) { Ran = true }
func Invoke(i I)      { i.M(nil) }
func main()           { Invoke(W[int]{}); println(Ran) }
