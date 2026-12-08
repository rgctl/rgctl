package main
import "reflect"
var Ran bool
func Target(){Ran=true}
func Invoke(){calls:=map[string]func([]reflect.Value)[]reflect.Value{"x":reflect.ValueOf(Target).Call};calls["x"](nil)}
func main(){Invoke();println("ran",Ran)}
