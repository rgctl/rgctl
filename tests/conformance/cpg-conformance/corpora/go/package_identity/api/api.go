package api

import "fmt"

type Sealed interface{ hidden() }
type Inner struct{}

func (*Inner) hidden() { fmt.Println("api.Inner.hidden") }
func Invoke(s Sealed)  { s.hidden() }
