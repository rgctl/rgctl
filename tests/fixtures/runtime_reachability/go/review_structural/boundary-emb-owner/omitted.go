package main

type B struct{}
type W struct {
	A
	B
}

func (W) Tag() {}
