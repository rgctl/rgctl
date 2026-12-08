//go:build !alpha

package main

type X = string
type A = []X

func (W) M([]string, []int) { println("string") }
