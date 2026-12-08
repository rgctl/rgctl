package main
var Ran, RanStored bool
type Fn func(int,int,int)
func A(x,y,z int){}
func B(x,y,z int){Ran=true}
func C(x,y,z int){RanStored=true}
func(f *Fn) Set(dummy bool){*f=B}
func(f *Fn) Store(){*f=C}
func Invoke(){var f Fn=A;((f)).Set(false);f(1,2,3)}
func Stored(){var f Fn=A;callbacks:=[]func(){f.Store};callbacks[0]();f(4,5,6)}
func main(){Invoke();Stored();println(Ran&&RanStored)}
