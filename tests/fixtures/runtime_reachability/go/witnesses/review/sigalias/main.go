package main

type Octet = uint8
type I interface{ M(func(byte, Octet)) }
type W struct{}

func (W) M(func(uint8, uint8)) { println("W.M") }
func Invoke(i I)               { i.M(nil) }
func main()                    { Invoke(W{}) }
