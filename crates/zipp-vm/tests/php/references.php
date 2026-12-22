<?php
error_reporting(0);
function j($v) { echo json_encode($v), "\n"; }
function inc(&$x) { $x++; } function add(&$a) { $a[] = 1; } function look(&$x) {} function val($x) {}
$t = ['a' => 1]; inc($t['new']); j($t);
$q = []; add($q['list']); add($q['list']); add($q['x']['y']); j($q);
$o = new stdClass; inc($o->z); add($o->l); j($o);
$n = null; inc($n['k']['m']); look($n['only']); val($n['not']); j($n);
class R { private $d = ['x' => 1]; public static $s = [1]; public $p = 1; function &get($k) { return $this->d[$k]; } function dump() { j($this->d); } }
$o = new R; $x = &$o->get('x'); $x = 5; $o->dump(); $y = $o->get('x'); $y = 6; $o->dump(); $z = &$o->get('new'); $z = 7; $o->dump();
$a = [1, 2]; foreach ($a as &$v) { if (count($a) < 5) $a[] = $v + 10; $v = $v * 2; } unset($v); j($a);
$a = [1, 2, 3]; foreach ($a as &$v) {} foreach ($a as $v) {} j($a); unset($v);
$a = [1, 2, 3]; foreach ($a as $k => &$v) { if ($k == 0) unset($a[1]); $v *= 10; } unset($v); j($a);
$a = ['x' => [1, 2], 'y' => [3]]; foreach ($a as &$row) foreach ($row as &$c) $c++; unset($row, $c); j($a);
$a = [1, 2]; $r = &$a[0]; $b = $a; $b[0] = 9; j([$a, $b]); unset($r);
$a = [1, 2]; $b = &$a; $b[] = 3; j($a); $c = $a; $c[] = 4; j([$a, $c]); unset($b);
$arr = [3, 1, 2]; $s = &$arr[1]; sort($arr); $s = 'r'; j($arr);
$f = function () use (&$cnt) { return ++$cnt; }; $f(); $f(); j($cnt);
function &pick(array &$a, $k) { return $a[$k]; } $m = ['p' => 1]; $e = &pick($m, 'p'); $e = 2; $e2 = &pick($m, 'q'); $e2 = 3; unset($e, $e2); j($m);
$src = [1, [2, 3]]; [$p, [, &$i]] = $src; $i = 'I'; j([$p, $src]); unset($i);
['k' => &$w] = $src2; $w = 1; j($src2); unset($w);
class S { public $l = []; public $o; public ?array $t = null; static $st = []; }
$s = new S; $s->l['a'][] = 1; $s->l['a'][] = 2; $s->o ??= new S; $s->o->l[] = 3; $s->t['q'] = 1; S::$st['z'][] = 5; j([$s, S::$st]);
$l = &$s->l; $l['b'] = 1; $cl = clone $s; $cl->l['c'] = 1; j([$s->l, $cl->l]); unset($l);
$g1 = 1; function gl() { global $g1, $g2; $g1++; $g2 = 'new'; $GLOBALS['g3'] = 3; } gl(); j([$g1, $g2, $g3]);
function st() { static $n = 0, $a = []; $a[] = ++$n; return $a; } st(); j(st());
$x = 1; $y = &$x; $z = $y; $z++; $y++; j([$x, $y, $z]); $arr = [&$x, 'k' => &$y]; $arr[0]++; j([$x, $arr]);
array_walk($arr, function (&$v, $k, $u) { $v .= $u; }, '!'); j([$arr, $x]);
usort($src, fn($a, $b) => is_array($a) <=> is_array($b)); $str = 'abc'; $str[1] = 'X'; $str[5] = 'Y'; j([$src, $str]);
