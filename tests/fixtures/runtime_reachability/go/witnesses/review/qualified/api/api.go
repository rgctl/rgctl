package api
type Token struct{}
type Store interface { Save(Token) }
