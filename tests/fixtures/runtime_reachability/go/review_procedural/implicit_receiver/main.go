package main
var Ran bool
type Fn func(int,int,int)
func A(x,y,z int){}
func B(x,y,z int){Ran=true}
func(f *Fn) Set(dummy bool){*f=B}
func Invoke(){var f Fn=A;((f)).Set(false);f(1,2,3)}
func main(){Invoke();println(Ran)}
