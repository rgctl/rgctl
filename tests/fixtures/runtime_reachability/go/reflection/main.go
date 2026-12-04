package main

import (
	"fmt"
	"reflect"
)

type SQLStore struct{}

func (SQLStore) Save() { fmt.Println("SQLStore.Save") }
func Invoke()          { reflect.ValueOf(SQLStore{}).MethodByName("Save").Call(nil) }
func main()            { Invoke() }
