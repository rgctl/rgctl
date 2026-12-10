package main

import "example.org/project/dep"

type I interface{ M() }

func Invoke(x I) { x.M() }
func main()      { Invoke(dep.W{}); dep.Exported() }
