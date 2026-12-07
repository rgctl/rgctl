package main
type Left struct{}
type Right struct{}
type W struct { Left; Right }
type I interface { Mark(); M() }
func (W) Mark() {}
func Invoke(i I) { i.M() }
func main() { Invoke(W{}) }
