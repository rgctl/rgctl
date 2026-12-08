package main

import (
	"fmt"
	"proof/fixture/events"
	"time"
)

var done = make(chan struct{})

func Handler() { fmt.Println("Handler"); close(done) }
func Tick()    { fmt.Println("Tick"); events.Dispatch() }
func main()    { events.Register(Handler); time.AfterFunc(0, Tick); <-done }
