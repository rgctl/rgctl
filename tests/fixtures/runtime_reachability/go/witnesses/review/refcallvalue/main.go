package main
import "reflect"
var Ran bool
func B(){Ran=true}
func Invoke(r reflect.Value){dispatch:=r.Call;dispatch(nil)}
func main(){Invoke(reflect.ValueOf(B));println(Ran)}
