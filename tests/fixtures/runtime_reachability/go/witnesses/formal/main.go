package main

var ran bool

func A()              {}
func B()              { ran = true }
func Invoke(f func()) { f() }
func main()           { Invoke(A); via := Invoke; via(B); println(ran) }
