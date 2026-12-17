package dep

type W struct{}

func (W) M()    { println("M") }
func Exported() { println("Exported") }

type Other struct{}

func (Other) M(int) {}
