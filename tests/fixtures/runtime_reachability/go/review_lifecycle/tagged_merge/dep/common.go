package dep

type A struct{}
type B struct{}
type Local struct{ Choice }

func (A) M() { println("A.M") }
func (B) M() { println("B.M") }
func (A) N() { println("A.N") }
func (B) N() { println("B.N") }
