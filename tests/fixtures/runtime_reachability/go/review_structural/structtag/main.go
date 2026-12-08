package main

var Ran bool

type I interface {
	M(struct {
		A string `json:"a"`
	})
}
type W struct{}

func (W) M(struct {
	A string "json:\"a\""
}) { Ran = true }
func Invoke(i I) {
	i.M(struct {
		A string `json:"a"`
	}{})
}
func main() { Invoke(W{}); println(Ran) }
