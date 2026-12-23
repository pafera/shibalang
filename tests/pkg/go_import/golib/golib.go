package main

import "C"

//export go_add
func go_add(a, b C.int) C.int {
	return a + b
}

//export go_scale
func go_scale(value C.double, factor C.double) C.double {
	return value * factor
}

func main() {}
