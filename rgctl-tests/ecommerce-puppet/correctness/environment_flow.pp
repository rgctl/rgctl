$selected = 7
function operand_environment_read() >> Integer { $::selected }

function operand_environment_capture(Integer $selected) >> Array { [1].map |$entry| { $selected } }
