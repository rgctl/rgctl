//go:build alpha

package main

type X = int
type A = []X

func (W) M([]int, map[string]int) { println("int") }
