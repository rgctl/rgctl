package main

var Ran bool

func A()                  {}
func B()                  { Ran = true }
func factory() (f func()) { defer func() { f = B }(); return A }
func Invoke()             { f := factory(); f() }
func main()               { Invoke(); println(Ran) }
