package main

import "sample/api"

var Ran bool

type I interface{ M(api.Token) }
type W struct{}

func (W) M(int)  { Ran = true }
func Invoke(i I) { i.M(0) }
func main()      { Invoke(W{}); println(Ran) }
