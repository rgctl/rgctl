let selected: number = 7;
function operand_environment_read(): number { return selected; }

function operand_environment_capture(selected: number): number { const callback = () => selected; return callback(); }
