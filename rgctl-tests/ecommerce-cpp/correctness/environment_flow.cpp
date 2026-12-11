int selected = 7;
int operand_environment_read() { return selected; }

int operand_environment_capture(int selected) { auto callback = [&]() { return selected; }; return callback(); }
