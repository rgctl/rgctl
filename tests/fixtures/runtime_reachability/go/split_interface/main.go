package main

type Store interface{ Save() }

func Invoke(s Store) { s.Save() }
func main()          { Invoke(SQLStore{}) }
