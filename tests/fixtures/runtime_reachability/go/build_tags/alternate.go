//go:build proofalt

package main

import "fmt"

type Alternate struct{}
type Runner interface{ Run() }

func (Alternate) Run() { fmt.Println("Alternate.Run") }

func Invoke(r Runner) { r.Run() }
func Start()          { Invoke(Alternate{}) }
