class EnvironmentFlow { static int selected = 7; int instanceSelected = 8; EnvironmentFlow() {} static int operand_environment_read() { return selected; } }

class EnvironmentCapture { static int operand_environment_capture(int selected) { java.util.function.IntSupplier callback = () -> selected; return callback.getAsInt(); } }
