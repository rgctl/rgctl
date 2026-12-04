package main

import "fmt"

type Task interface{ Run() }
type NilTask struct{}

func (*NilTask) Run() { fmt.Println("NilTask.Run") }
func InvokeReturned() { Provide().Run() }
func main()           { InvokeReturned() }
