package main

import "fmt"

type Text interface{ Read() string }
type Box[T any] struct{ v T }

func (b Box[T]) Read() T { fmt.Println("Box.Read"); return b.v }

type Alias = Box[string]

func Consume(t Text) { t.Read() }
func main()          { Consume(Alias{"value"}); _ = Box[int]{42} }
