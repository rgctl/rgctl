package main

var Ran bool

type I interface {
	M(interface {
		Read()
		Close()
	})
}
type W struct{}

func (W) M(interface {
	Close()
	Read()
})               { Ran = true }
func Invoke(i I) { i.M(nil) }
func main()      { Invoke(W{}); println(Ran) }
