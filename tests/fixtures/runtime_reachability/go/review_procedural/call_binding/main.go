package main
import "example.test/procedural/foreign"
var Ran bool
func F(x int){}
func B(){Ran=true}
type Box struct{F func()}
func Field(a Box){F(1);a.F()}
func Qualified(){F(1);foreign.F()}
func main(){foreign.F=B;Field(Box{B});Qualified();println(Ran)}
