package wrap

import "probe/middle"

type W struct{ middle.V }

func (W) Mark() {}
