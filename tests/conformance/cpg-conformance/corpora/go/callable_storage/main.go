package main

import "fmt"

type Worker struct{}

func (Worker) Run() { fmt.Println("Worker.Run") }
func Make(w Worker) func() {
	method := w.Run
	return func() { fmt.Println("Make.func1"); method() }
}
func Dispatch(actions map[string]func(), name string) { actions[name]() }
func main()                                           { Dispatch(map[string]func(){"run": Make(Worker{})}, "run") }
