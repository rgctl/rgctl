package main

import a "proof/fixture/api"

type Alias = a.Inner
type Relay struct{ *Alias }
type Decoy struct{}

func (Decoy) hidden() {}
func main()           { a.Invoke(Relay{}) }
