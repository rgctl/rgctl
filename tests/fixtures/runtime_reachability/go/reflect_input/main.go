package main

import (
	"fmt"
	"os"
	"reflect"
)

type API struct{}

func (API) Ping() { fmt.Println("API.Ping") }
func (API) Echo() { fmt.Println("API.Echo") }
func SelectName(name string) {
	method := reflect.ValueOf(API{}).MethodByName(name)
	if method.IsValid() {
		method.Call(nil)
	}
}
func NeedsArgument(int) { fmt.Println("NeedsArgument") }
func Reject(f any) {
	defer func() {
		if recover() == nil {
			panic("expected a rejected reflection call")
		}
		fmt.Println("Reject.func1")
	}()
	reflect.ValueOf(f).Call(nil)
}
func main() {
	Reject(NeedsArgument)
	for _, name := range os.Args[1:] {
		SelectName(name)
	}
}
