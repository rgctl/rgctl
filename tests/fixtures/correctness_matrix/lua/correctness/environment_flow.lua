selected = 7
function operand_environment_read() return selected end

function operand_environment_capture(selected) local callback = function() return selected end; return callback() end
