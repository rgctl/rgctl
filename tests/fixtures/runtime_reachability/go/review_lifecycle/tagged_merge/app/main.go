package main

import "example.org/project/dep"

type I interface {
	M()
	N()
}
type Outer struct {
	dep.Branch
	dep.Local
}

func main() { var i I = Outer{}; i.M(); i.N() }
