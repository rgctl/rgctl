package main
var Ran bool
func A(){}
func B(){Ran=true}
func choose(flag bool)(f func()){if flag{return A};f=B;return}
func Invoke(){f:=choose(false);f()}
func main(){Invoke();println(Ran)}
