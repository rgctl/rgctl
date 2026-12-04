package main

import "fmt"

type Runner interface{ Run() }
type Service interface {
	Run()
	Close()
}

type A struct{}

func (A) Run() { fmt.Println("A.Run") }

type B struct{}

func (B) Run() { fmt.Println("B.Run") }

// Wrapper also implements Runner, so its promoted Run introduces a delegation cycle.
type Wrapper struct{ Runner }

func (Wrapper) Close() {}

type Other interface{ Run(int) }
type Counter struct{}

func (Counter) Run(int) {}

func Invoke(s Service) { s.Run() }
func main() {
	Invoke(Wrapper{Wrapper{A{}}})
	Invoke(Wrapper{B{}})
}
