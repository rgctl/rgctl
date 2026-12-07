package main

type Contract interface{ M() }

func Invoke(c Contract) { c.M() }
func main()             { Invoke(W{}) }
