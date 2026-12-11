let selected = 7;
function operand_environment_read() { return selected; }

function operand_environment_capture(selected) { const callback = () => selected; return callback(); }
