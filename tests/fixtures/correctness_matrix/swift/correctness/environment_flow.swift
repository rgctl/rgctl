let selected: Int = 7
func operand_environment_read() -> Int { return selected }

func operand_environment_capture(_ selected: Int) -> Int { let callback = { selected }; return callback() }
