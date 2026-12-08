package main

var Ran bool

type A struct{}
type B struct{}

func (A) M() { Ran = true }
func (B) N() {}

type I interface {
	M()
	N()
}

func Invoke(i I) { i.M() }
func main() {
	Invoke(struct {
		A
		B
	}{})
	println(Ran)
}
