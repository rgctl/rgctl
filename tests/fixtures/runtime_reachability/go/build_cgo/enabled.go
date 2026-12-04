//go:build cgo

package main

import "fmt"

func CgoBuild() { fmt.Println("CgoBuild") }
func Select()   { CgoBuild() }
