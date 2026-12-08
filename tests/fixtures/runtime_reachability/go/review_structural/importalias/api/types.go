package api

type Token = int
type Arg int
type Foreign struct{}

func (Foreign) Different(Arg) {}

type Bucket[T any] = []T
