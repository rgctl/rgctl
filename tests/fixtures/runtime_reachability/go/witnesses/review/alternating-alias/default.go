//go:build !alpha

package main

type Token = Right

func main() { Invoke(V{}, "x"); println(Ran) }
