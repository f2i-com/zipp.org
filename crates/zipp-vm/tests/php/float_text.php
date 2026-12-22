<?php
error_reporting(0);
foreach ([0.1 + 0.2, 1 / 3, 1e15, 1e14, 1e25, 1.5e-7, 0.0001, 0.00001, 123456789012345678.0, 1e22, -0.0, 2.0, 1e100, INF, -INF, NAN, 100000000000000000000, 5e-324, 1.7976931348623157e308] as $x) {
    echo $x, ' | ', var_export($x, true), ' | ', serialize($x), ' | ', print_r($x, true), ' | ';
    var_dump($x);
}
$x = 0.1 + 0.2;
var_dump(unserialize(serialize($x)) === $x, "$x", json_encode([$x, 1e25, 10.0, -0.0, 1e-7]), json_encode(10.0, JSON_PRESERVE_ZERO_FRACTION));
