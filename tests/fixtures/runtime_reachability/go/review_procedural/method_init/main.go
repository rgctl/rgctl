package main
var Ran bool
type W struct{}
func(W)init(){Ran=true}
var methods=[]func(){W{}.init}
func Invoke(){methods[0]()}
func main(){Invoke();println(Ran)}
