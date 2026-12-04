int selected = 7;
int operand_environment_read() { return selected; }

int operand_environment_capture(int selected) { final callback = () { return selected; }; return callback(); }
