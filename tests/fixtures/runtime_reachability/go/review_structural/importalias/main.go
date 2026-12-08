package main

import "sample/api"

var Ran bool

type I interface {
	M(api.Token, api.Bucket[int])
}
type W struct{}

func (W) M(int, []int) { Ran = true }
func Invoke(i I)       { i.M(0, nil) }
func main()            { Invoke(W{}); println(Ran) }
