//go:build !alpha

package dep

type Branch struct{}
type Choice struct{}

func (Branch) M() { B{}.M() }
func (Choice) N() { B{}.N() }
