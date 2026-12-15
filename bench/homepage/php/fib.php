<?php
function fib(int $n): int {
    return $n < 2 ? $n : fib($n - 1) + fib($n - 2);
}

$start = hrtime(true);
$result = fib(30);
$seconds = (hrtime(true) - $start) / 1000000000;
echo $result, "\n";
error_log(sprintf("@bench-time %.6f", $seconds));
