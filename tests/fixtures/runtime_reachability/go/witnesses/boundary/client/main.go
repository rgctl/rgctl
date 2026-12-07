package client

var Ran bool

func A()              {}
func B()              { Ran = true }
func Internal()       { Invoke(A) }
func Invoke(f func()) { f() }
