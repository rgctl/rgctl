package main

import "fmt"

func Boot()                                           { fmt.Println("Boot") }
func init()                                           { Boot() }
func AsyncTarget(done chan struct{})                  { fmt.Println("AsyncTarget"); close(done) }
func DeferredTarget()                                 { fmt.Println("DeferredTarget") }
func Spawn(f func(chan struct{}), done chan struct{}) { go f(done) }
func Later(f func())                                  { defer f() }
func main() {
	done := make(chan struct{})
	Spawn(AsyncTarget, done)
	<-done
	Later(DeferredTarget)
}
