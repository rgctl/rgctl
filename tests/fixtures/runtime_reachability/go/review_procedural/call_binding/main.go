package main
import "example.test/procedural/foreign"
var Ran bool
func A(){}
func F(x int)func(){return A}
func B(){Ran=true}
type Box struct{F func()}
func Field(a Box){F(1);a.F()}
func Qualified(){F(1);foreign.F()}
func main(){foreign.F=B;Field(Box{B});Qualified();Result(FactoryBox{Factory});println(Ran)}
type FactoryBox struct{F func()func()}
func Factory()func(){return B}
func Result(a FactoryBox){F(1);f:=a.F();f()}
