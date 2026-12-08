package main

var Ran bool

type Bucket[T any] = []T
type I interface{ M(Bucket[int]) }
type W struct{}

func (W) M([]int) { Ran = true }
func Invoke(i I)  { i.M(nil) }
func main()       { Invoke(W{}); println(Ran) }
