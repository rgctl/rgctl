package operandflow
var selected = 7
func operand_environment_read() int { return selected }

func operand_environment_capture(selected int) int { callback := func() int { return selected }; return callback() }
