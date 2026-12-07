package main
var Ran bool
type I interface{M(func(a int) (b int))}
type W struct{}
func(W)M(func(int)int){Ran=true}
func Invoke(i I){i.M(nil)}
func main(){Invoke(W{});println(Ran)}
