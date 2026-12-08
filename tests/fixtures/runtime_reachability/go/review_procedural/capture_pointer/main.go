package main
var Ran bool
func A(){}
func B(){Ran=true}
func Invoke(){f:=A;func(){p:=&f;*p=B}();f()}
func main(){Invoke();println(Ran)}
