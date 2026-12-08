//go:build !cgo

package main

import "fmt"

func PureBuild() { fmt.Println("PureBuild") }
func Select()    { PureBuild() }
