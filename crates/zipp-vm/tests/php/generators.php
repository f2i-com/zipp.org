<?php
error_reporting(0);
function yf() { yield 1; return 4; }
function yy() { $r = yield from yf(); echo 'r=', var_export($r, true), "\n"; $s = yield from [10, 20]; var_dump($s); $t = yield from new ArrayIterator(['k' => 'v']); var_dump($t); return 'done'; }
foreach ($g = yy() as $k => $v) echo "$k=>$v\n";
echo $g->getReturn(), "\n";
$g = (function () { yield from [1, 2]; yield 3; yield 'a' => 4; yield 5; yield 10 => 6; yield 7; })(); foreach ($g as $k => $v) echo "$k=>$v "; echo "\n";
function inner() { $x = yield 'a'; echo "got $x\n"; $y = yield 'b'; echo "got $y\n"; return 'R'; }
function outer() { $r = yield from inner(); echo "inner gave $r\n"; $z = yield 'c'; echo "got $z\n"; }
$g = outer(); echo $g->current(), $g->send(1), $g->send(2), "\n"; $g->send(3); var_dump($g->valid(), $g->current());
function thrower() { try { yield 1; } catch (Exception $e) { echo 'caught ', $e->getMessage(), "\n"; yield 2; } finally { echo "fin\n"; } }
function wrap() { yield from thrower(); yield 3; } $g = wrap(); $g->current(); echo $g->throw(new Exception('E')), "\n"; $g->next(); echo $g->current(), "\n";
function &refgen(array &$a) { foreach ($a as $k => &$v) yield $k => $v; } $d = [1, 2]; foreach (refgen($d) as &$v) $v *= 10; unset($v); echo json_encode($d), "\n";
$g = (function () { yield 1; })(); foreach ($g as $_) {} try { foreach ($g as $_) {} } catch (Exception $e) { echo $e->getMessage(), "\n"; }
$g = yf(); try { $g->getReturn(); } catch (Exception $e) { echo $e->getMessage(), "\n"; }
echo implode(',', iterator_to_array((function () { yield 1; yield from [2, 3]; yield 4; })(), false)), "\n";
