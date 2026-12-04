<?php
$selected = 7;
function operand_environment_read() { global $selected; return $selected; }

function operand_environment_capture($selected) { $callback = function() use ($selected) { return $selected; }; return $callback(); }

function operand_environment_no_capture($selected) { $callback = function() { return $selected; }; return $callback(); }
