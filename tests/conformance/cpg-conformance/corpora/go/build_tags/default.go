//go:build !proofalt

package main

import "fmt"

type Default struct{}
type Runner interface{ Run() }

func (Default) Run() { fmt.Println("Default.Run") }

func Invoke(r Runner) { r.Run() }
func Start()          { Invoke(Default{}) }
