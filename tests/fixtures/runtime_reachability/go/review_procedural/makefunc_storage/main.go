package main
import "reflect"
var Ran bool
var signature=reflect.TypeOf((func())(nil))
type Maker = func(reflect.Type,func([]reflect.Value)[]reflect.Value)reflect.Value
func Bridge(v []reflect.Value)[]reflect.Value{Ran=true;return nil}
func Invoke(){ms:=[]Maker{reflect.MakeFunc};ms[0](signature,Bridge).Interface().(func())()}
func main(){Invoke();println("ran",Ran)}
