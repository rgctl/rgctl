static selected: i32 = 7;
fn operand_environment_read() -> i32 { return selected; }

fn operand_environment_capture(selected: i32) -> i32 { let callback = || selected; return callback(); }
