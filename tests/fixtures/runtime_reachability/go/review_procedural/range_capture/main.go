package main
var Ran bool
func Sequence(yield func(int)bool){f:=func(){yield(1)};f()}
func Visit(){Ran=true}
func Invoke(){for range Sequence{Visit()}}
func main(){Invoke();println(Ran)}
