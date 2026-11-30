class EnvironmentFlow { static int selected = 7; static int operand_environment_read() { return selected; } }

class EnvironmentCapture { static int operand_environment_capture(int selected) { java.util.function.IntSupplier callback = () -> selected; return callback.getAsInt(); } }
