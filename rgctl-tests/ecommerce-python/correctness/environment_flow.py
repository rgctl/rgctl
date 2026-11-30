selected = 7
def operand_environment_read():
 return selected

def operand_environment_capture(selected):
 callback = lambda: selected
 return callback()
