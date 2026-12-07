package main

type MyInt = int
type Contract interface{ M(MyInt) }
type Worker struct{}

var ran bool

func (Worker) M(x int)  { ran = true }
func Invoke(c Contract) { c.M(1) }
func main()             { Invoke(Worker{}); println(ran) }
