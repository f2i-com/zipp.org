<?php
function inventory(int $orders): int {
    $units = [];
    for ($i = 0; $i < $orders; ++$i) {
        $sku = 'sku-' . ($i % 64);
        $units[$sku] = ($units[$sku] ?? 0) + 1 + ($i % 5);
    }

    $value = 0;
    foreach ($units as $sku => $quantity) {
        $price = 100 + (int) substr($sku, 4);
        $value += $quantity * $price;
    }
    return $value;
}

$start = hrtime(true);
$result = inventory(300000);
$seconds = (hrtime(true) - $start) / 1000000000;
echo $result, "\n";
error_log(sprintf("@bench-time %.6f", $seconds));
