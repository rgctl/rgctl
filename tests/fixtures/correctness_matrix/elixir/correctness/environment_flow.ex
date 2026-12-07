defmodule EnvironmentFlow do
 def operand_environment_capture(selected) do
  callback = fn -> selected end
  callback.()
 end
end
