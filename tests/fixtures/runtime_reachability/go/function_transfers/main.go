package main

import "fmt"

type Handler func()
type Job struct{ run Handler }

func FieldTarget()              { fmt.Println("FieldTarget") }
func ChannelTarget()            { fmt.Println("ChannelTarget") }
func Before()                   { fmt.Println("Before") }
func After()                    { fmt.Println("After") }
func ThroughField(j Job)        { j.run() }
func Receive(ch <-chan Handler) { (<-ch)() }
func Rebind() {
	f := Handler(Before)
	call := func() { f() }
	call()
	f = After
	call()
}
func main() {
	ThroughField(Job{FieldTarget})
	ch := make(chan Handler, 1)
	ch <- ChannelTarget
	Receive(ch)
	Rebind()
}
