package main
type W struct{}
func A() {}
func B() { println("entered B") }
func (w W) Invoke(f func()) { f() }
func main() { var w W; w.Invoke(A); unbound := W.Invoke; unbound(w, B) }
