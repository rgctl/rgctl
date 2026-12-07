package main

import . "reflect"

var ran bool

func Bridge([]Value) []Value       { ran = true; return nil }
func Invoke(f func(int, int, int)) { f(1, 2, 3) }
func main() {
	var f func(int, int, int)
	mk := MakeFunc; f = mk(TypeOf(f), Bridge).Interface().(func(int, int, int))
	Invoke(f)
	println(ran)
}
