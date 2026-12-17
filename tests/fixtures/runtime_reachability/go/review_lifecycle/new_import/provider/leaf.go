package provider

type Leaf struct{}

func (Leaf) M() { println("entered M") }
