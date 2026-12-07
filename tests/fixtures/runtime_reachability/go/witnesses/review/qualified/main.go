package main
import "example.test/qualified/api"
type Writer struct{}
func (Writer) Save(api.Token) { println("entered Writer.Save") }
var _ api.Store = Writer{}
func Invoke(s api.Store) { s.Save(api.Token{}) }
func main() { Invoke(Writer{}) }
