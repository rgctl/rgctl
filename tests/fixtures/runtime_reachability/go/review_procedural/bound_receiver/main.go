package main
var Ran bool
func A(){}
func B(){Ran=true}
type W struct{}
func(W)Run(f func()){f()}
func Supply(){W{}.Run(A)}
func Invoke(){W:=W{};g:=W.Run;g(B)}
func main(){Supply();Invoke();println(Ran)}
