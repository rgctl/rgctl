package main

var Ran bool

type I interface{ M(func(int, int)) }
type W[T any] struct{}

func (W[T]) M(func(T, int)) { Ran = true }
func Invoke(i I)            { i.M(nil) }
func main()                 { Invoke(W[int]{}); println(Ran) }
