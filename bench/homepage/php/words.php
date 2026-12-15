<?php
function countWords(int $lines): int {
    $matches = 0;
    for ($i = 0; $i < $lines; ++$i) {
        $text = "Line $i: the quick brown fox jumps over the lazy dog.";
        foreach (explode(' ', strtolower($text)) as $word) {
            if (strlen(trim($word, '.:')) >= 4) {
                ++$matches;
            }
        }
    }
    return $matches;
}

$start = hrtime(true);
$result = countWords(30000);
$seconds = (hrtime(true) - $start) / 1000000000;
echo $result, "\n";
error_log(sprintf("@bench-time %.6f", $seconds));
