package main

import "fmt"

type Store interface{ Save() }
type Token int

func (Token) Save()  { fmt.Println("Token.Save") }
func Invoke(s Store) { s.Save() }
func main()          { Invoke(Token(1)) }
