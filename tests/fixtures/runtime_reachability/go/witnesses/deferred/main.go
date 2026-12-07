package main

var ran bool

func A()              {}
func B()              { ran = true }
func Launch(f func()) { defer f() }
func main()           { Launch(A); via := Launch; via(B); println(ran) }
