package main

import (
	"fmt"
	"reflect"
)

type SQLStore struct{}

func (SQLStore) Save()   { fmt.Println("SQLStore.Save") }
func (SQLStore) Load()   { fmt.Println("SQLStore.Load") }
func ByName(name string) { reflect.ValueOf(SQLStore{}).MethodByName(name).Call(nil) }
func main()              { ByName("Load"); ByName("Save") }
