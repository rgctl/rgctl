package main
import a "sample/shared"
var Ran bool
type I interface{M(a.T)}
func Invoke(i I){i.M(a.T{})}
func main(){Invoke(W{});println(Ran)}
