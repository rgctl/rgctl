package main

import "reflect"

var Ran bool

func B()                                                           { Ran = true }
func method(r reflect.Value) func([]reflect.Value) []reflect.Value { return r.Call }
func Dispatch()                                                    { call := method(reflect.ValueOf(B)); call(nil) }
func main()                                                        { Dispatch(); println(Ran) }
