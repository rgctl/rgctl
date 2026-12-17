//go:build alpha

package dep

type Branch struct{}
type Choice struct{}

func (Branch) M() { A{}.M() }
func (Choice) N() { A{}.N() }
