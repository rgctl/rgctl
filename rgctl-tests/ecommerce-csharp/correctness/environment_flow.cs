int selected = 7;
int operand_environment_read() { return selected; }

class EnvironmentCapture { static int operand_environment_capture(int selected) { System.Func<int> callback = () => selected; return callback(); } }
