package main
var Ran bool
func A(){}
func B(){Ran=true}
func Pick(){}
func Invoke(){Pick:=B;f:=func(){Pick()};f()}
func main(){Invoke();println(Ran)}
