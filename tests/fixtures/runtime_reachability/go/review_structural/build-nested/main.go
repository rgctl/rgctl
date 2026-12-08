package main

type W struct{}
type I interface{ M(A) }

func Invoke(x I) { x.M(nil) }
func main()      { Invoke(W{}) }
