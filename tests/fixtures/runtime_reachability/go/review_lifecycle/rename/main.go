package libs
type W struct{}
func A() {}
func B() { println("B") }
func (W) Invoke(f func()) { f() }
func Internal(w W) { w.Invoke(A) }
func main() {}
