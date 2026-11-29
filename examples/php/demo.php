<?php
declare(strict_types=1);

class Greeter {
    public function __construct(private string $target) {}
    public function greet(int $n): string {
        return "Hello, {$this->target}! count={$n}";
    }
}

$g = new Greeter("ZIPP Modular PHP Plugin");
echo $g->greet(42) . "\n";

$items = ["alpha" => 10, "beta" => 20, "gamma" => 30];
echo "json=" . json_encode($items) . "\n";

$sum = 0;
for ($i = 1; $i <= 200000; $i++) {
    $sum += ($i * 3) ^ ($i >> 1);
}
echo "sum=" . $sum . "\n";
