package main

var Ran bool

type Left = int
type Right = string
type I interface{ M(Token) }
type W struct{}
type V struct{}

func (W) M(int)           { Ran = true }
func (V) M(string)        { Ran = true }
func Invoke(i I, t Token) { i.M(t) }
