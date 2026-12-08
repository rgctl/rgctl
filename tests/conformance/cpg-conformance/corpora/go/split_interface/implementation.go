package main

import "fmt"

type SQLStore struct{}

func (SQLStore) Save() { fmt.Println("SQLStore.Save") }
