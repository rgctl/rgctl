package main
import "sample/shared"
func Invoke(){shared.F()}
func main(){Invoke();println(shared.Ran)}
