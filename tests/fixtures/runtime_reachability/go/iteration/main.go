package main

import "fmt"

func Sequence(yield func(int) bool) { fmt.Println("Sequence"); yield(1) }
func Visit(n int)                   { fmt.Println("Visit") }
func RangeOver(seq func(func(int) bool)) {
	for n := range seq {
		Visit(n)
	}
}
func main() { RangeOver(Sequence) }
