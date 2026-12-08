package main

import "fmt"

var hook = func() { fmt.Println("hook.func1"); PackageTarget() }
var initialized = Initialize()

func Initialize() bool { hook(); return true }
func PackageTarget()   { fmt.Println("PackageTarget") }
func First()           { fmt.Println("First") }
func Second()          { fmt.Println("Second") }
func init()            { First() }
func init()            { Second() }
func main()            {}
