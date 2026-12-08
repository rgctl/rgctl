package main
var Ran bool
func A(){}
func B(){Ran=true}
func Invoke(){f:=A;ch:=make(chan func(),1);ch<-B;select{case f=<-ch:default:};f()}
func main(){Invoke();println(Ran)}
