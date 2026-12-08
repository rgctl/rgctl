package main

import "reflect"

var Ran bool

func B()                                                  { Ran = true }
func Dispatch(call func([]reflect.Value) []reflect.Value) { call(nil) }
func main()                                               { Dispatch(reflect.ValueOf(B).Call); println(Ran) }
