package main

import (
	"fmt"
	"reflect"
)

type Ops struct{}

func (Ops) Alpha()                           { fmt.Println("Ops.Alpha") }
func (Ops) Beta()                            { fmt.Println("Ops.Beta") }
func Indexed(i int)                          { reflect.ValueOf(Ops{}).Method(i).Call(nil) }
func Variadic(...int)                        { fmt.Println("Variadic") }
func Spread(f any)                           { reflect.ValueOf(f).CallSlice([]reflect.Value{reflect.ValueOf([]int{1, 2})}) }
func Bridge([]reflect.Value) []reflect.Value { fmt.Println("Bridge"); return nil }
func Manufacture() func() {
	return reflect.MakeFunc(reflect.TypeOf(func() {}), Bridge).Interface().(func())
}
func UseMade(f func()) { f() }

type Slot struct{ F func() }

func Stored()                  { fmt.Println("Stored") }
func Assign(s *Slot, f func()) { reflect.ValueOf(s).Elem().FieldByName("F").Set(reflect.ValueOf(f)) }
func ReadBack(s Slot)          { reflect.ValueOf(s).Field(0).Interface().(func())() }
func main() {
	Indexed(0)
	Indexed(1)
	Spread(Variadic)
	UseMade(Manufacture())
	var s Slot
	Assign(&s, Stored)
	ReadBack(s)
}
