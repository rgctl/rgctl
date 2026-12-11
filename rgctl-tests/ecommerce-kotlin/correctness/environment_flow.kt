val selected: Int = 7
fun operand_environment_read(): Int { return selected }

fun operand_environment_capture(selected: Int): Int { val callback = { selected }; return callback() }
