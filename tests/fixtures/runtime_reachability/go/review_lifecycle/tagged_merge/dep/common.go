package dep

type A struct{}
type B struct{}
type Local struct{ Choice }

func (A) M() {}
func (B) M() {}
func (A) N() {}
func (B) N() {}
