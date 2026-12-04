package main

import "fmt"

func Invoke(callback func()) { callback() }
func Target()                { fmt.Println("Target") }
func main()                  { Invoke(Target) }
