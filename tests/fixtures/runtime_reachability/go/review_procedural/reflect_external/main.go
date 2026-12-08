package main
import "reflect"
var Ran bool
func Target(){Ran=true}
func Invoke(call func([]reflect.Value)[]reflect.Value){call(nil)}
