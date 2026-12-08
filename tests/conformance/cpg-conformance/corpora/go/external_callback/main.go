package main

import "fmt"

func Invoke() {
	DependencyInvoke(Target)
	callback := Supply()
	callback()
}
func Target()         { fmt.Println("Target") }
func ReturnedTarget() { fmt.Println("ReturnedTarget") }
func main()           { Invoke() }
