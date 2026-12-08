package main
var Ran bool
func A(){}
func B(){Ran=true}
func Apply(i int,f func()){f()}
func Pair()(int,func()){return 0,B}
func Supply(){Apply(0,A)}
func Invoke(){Apply(Pair())}
func main(){Supply();Invoke();println("ran",Ran)}
