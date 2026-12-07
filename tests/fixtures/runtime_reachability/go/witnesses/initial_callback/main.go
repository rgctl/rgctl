package main

var ran bool
var callback = B
var Trigger = callback()

func B() int { ran = true; return 1 }
func main()  { println(ran, Trigger) }
