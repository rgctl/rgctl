package main

import "fmt"

func Invoke() { Target() }
func Target() { fmt.Println("Target") }
func main()   { Invoke() }
