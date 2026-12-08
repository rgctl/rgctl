//go:build alpha

package main

type Token = Left

func main() { Invoke(W{}, 42); println(Ran) }
