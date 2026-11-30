$selected = 7
def operand_environment_read
 return $selected
end

def operand_environment_capture(selected)
 callback = -> { selected }
 return callback.call
end

def operand_environment_no_capture(selected)
 def environment_named_body
  selected
 end
 environment_named_body
end
