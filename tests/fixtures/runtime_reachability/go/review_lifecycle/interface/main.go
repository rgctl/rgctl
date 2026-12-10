package main

import "fmt"

type Store interface{ Save() }
type SQLStore struct{}

func (SQLStore) Save() { fmt.Println("SQLStore.Save") }

type MemoryStore struct{}

func (*MemoryStore) Save() { fmt.Println("MemoryStore.Save") }

type UnusedStore struct{}

func (UnusedStore) Save() { fmt.Println("UnusedStore.Save") }

type WrongSignature struct{}

func (WrongSignature) Save(int) {}
func Invoke(s Store)            { s.Save() }
func main()                     { Invoke(SQLStore{}); Invoke(&MemoryStore{}) }
