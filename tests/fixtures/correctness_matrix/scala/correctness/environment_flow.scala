val selected: Int = 7
def operand_environment_read(): Int = { return selected }

def operand_environment_capture(selected: Int): Int = { val callback = () => selected; return callback() }
