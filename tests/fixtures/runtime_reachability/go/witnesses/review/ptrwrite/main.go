package main

var Ran bool

func A()            {}
func B()            { Ran = true }
func set(p *func()) { *p = B }
func Invoke()       { f := A; set(&f); f() }
func main()         { Invoke(); println(Ran) }
