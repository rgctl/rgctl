package main

import "fmt"

type Runner interface{ Run() }
type First struct{}
type Second struct{}

func (First) Run()         { fmt.Println("First.Run") }
func (*Second) Run()       { fmt.Println("Second.Run") }
func Invoke[T Runner](v T) { v.Run() }
func main()                { Invoke(First{}); Invoke(&Second{}) }
