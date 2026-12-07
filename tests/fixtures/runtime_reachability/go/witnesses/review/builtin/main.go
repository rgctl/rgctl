package main
var Ran bool
type I interface{M(any,byte,rune)}
type W struct{}
func(W)M(interface{},uint8,int32){Ran=true}
func Invoke(i I){i.M(nil,0,0)}
func main(){Invoke(W{});println(Ran)}
