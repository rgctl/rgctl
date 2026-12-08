package main

import "fmt"

type Store interface{ Save() }
type Base struct{}

func (Base) Save() { fmt.Println("Base.Save") }

type Outer struct{ Base }

func Invoke(s Store) { s.Save() }
func main()          { Invoke(Outer{}) }
