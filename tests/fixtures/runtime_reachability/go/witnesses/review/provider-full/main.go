package main

import "sample/foreign"

var Ran bool

func B()      { Ran = true }
func init()   { foreign.F = B }
func Invoke() { foreign.F() }
func main()   { Invoke(); println(Ran) }
