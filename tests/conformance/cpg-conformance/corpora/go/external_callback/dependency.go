package main

func DependencyInvoke(callback func()) { callback() }
func Supply() func()                   { return ReturnedTarget }
