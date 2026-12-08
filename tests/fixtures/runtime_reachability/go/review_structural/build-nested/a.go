//go:build alpha

package main

type X = int
type A = []X

func (W) M([]int) { println("int") }
