<?php
error_reporting(0);
function j($v) { echo json_encode($v), "\n"; }
j(array_unique([[1], [1], [2]], SORT_REGULAR)); j(array_unique([1, '1', 1.0, true, 'a', 'A'])); j(array_unique([4, '4', 'b', 3, 'b'])); j(array_unique(['10', '1e1', 10], SORT_NUMERIC)); j(array_unique(['x' => 'a', 'y' => 'b', 'z' => 'a']));
$d = ["10", 9, "8a", true, null, 1.5]; foreach (['sort', 'rsort', 'asort', 'arsort'] as $f) foreach ([SORT_STRING, SORT_NUMERIC] as $fl) { $c = $d; $f($c, $fl); echo $f, $fl, ' '; j($c); }
$w = ["img12.png", "img10.png", "IMG2.png", "img1.png", "img2.png"]; foreach ([SORT_NATURAL, SORT_NATURAL | SORT_FLAG_CASE, SORT_STRING | SORT_FLAG_CASE, SORT_REGULAR] as $fl) { $c = $w; sort($c, $fl); j($c); } $c = $w; natsort($c); j($c); natcasesort($c); j($c);
$k = ['b' => 1, 'a' => 2, 10 => 3, 9 => 4, 'c' => 5]; foreach ([SORT_REGULAR, SORT_STRING, SORT_NUMERIC] as $fl) { $c = $k; ksort($c, $fl); j($c); $c = $k; krsort($c, $fl); j($c); }
$s = [['n' => 'b', 'v' => 1], ['n' => 'a', 'v' => 1], ['n' => 'c', 'v' => 0]]; usort($s, fn($x, $y) => $x['v'] <=> $y['v']); j($s); uasort($s, fn($x, $y) => strcmp($x['n'], $y['n'])); j($s); uksort($s, fn($x, $y) => $y - $x); j($s);
$a = [3, 1, 2]; $b = ['c', 'a', 'b']; array_multisort($a, $b); j([$a, $b]); $a = [1, 1, 2]; $b = [3, 1, 2]; array_multisort($a, SORT_DESC, $b, SORT_ASC); j([$a, $b]);
$m = [10, '9', 'x', 1.5, null, false, [1], 'X', '']; sort($m); j($m); j([5 <=> '5', 'a' <=> 'b', [1, 2] <=> [1, 3], null <=> false, 1.5 <=> 1]); $e = []; sort($e); j($e); $o = ['x' => 3, 'y' => 1]; sort($o); j($o); j([max([1, 5, 3]), min(2.5, 2), max('10', 9), max('a', 'b'), max([1, 2], [1, 3])]);
