package main
var enteredB, enteredC bool
func A(){}
func B(){enteredB=true}
type W struct{}
func(W)Run(f func()){f()}
func Supply(){W{}.Run(A)}
func Invoke(){W:=W{};g:=W.Run;g(B)}
func main(){Supply();Invoke();Expression();println(enteredB && enteredC)}
func C(){enteredC=true}
func Expression(){x:=(*W).Run;x(&W{},C)}
