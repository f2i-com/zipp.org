<?php
function sumTo(int $n): int {
    $total = 0;
    for ($i = 1; $i <= $n; ++$i) {
        $total += $i;
    }
    return $total;
}

$start = hrtime(true);
$result = sumTo(50000000);
$seconds = (hrtime(true) - $start) / 1000000000;
echo $result, "\n";
error_log(sprintf("@bench-time %.6f", $seconds));
