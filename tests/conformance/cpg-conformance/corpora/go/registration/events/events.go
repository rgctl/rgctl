package events

var callback func()

func Register(f func()) { callback = f }
func Dispatch()         { callback() }
