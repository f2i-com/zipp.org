<?php
error_reporting(0);
function t(callable $f, ...$a) { try { var_dump($f(...$a)); } catch (TypeError $e) { echo preg_replace(['/, called in.*/', '/\{closure:.*?:(\d+)\}/', '/ in \S.* on line/'], ['', '{closure:$1}', ' in F on line'], $e->getMessage()), "\n"; } }
$fs = ['if' => fn(int|float $c) => $c, 'is' => fn(int|string $c) => $c, 'fb' => fn(float|bool $c) => $c, 'ib' => fn(int|bool $c) => $c, 'sb' => fn(string|bool $c) => $c, 'i' => fn(int $c) => $c, 'f' => fn(float $c) => $c, 's' => fn(string $c) => $c, 'b' => fn(bool $c) => $c, 'ni' => fn(?int $c) => $c, 'fa' => fn(false|int $c) => $c, 'nf' => fn(null|float $c) => $c, 'it' => fn(iterable $c) => $c, 'ca' => fn(callable $c) => 1, 'ob' => fn(object $c) => 1];
foreach ($fs as $n => $f) foreach ([2.5, 3.0, "2.5", "3", "1e2", " 4", "5 ", "a", "", 5, true, false, null, 1e20, [], NAN] as $v) { echo $n, ' ', json_encode($v), ' '; t($f, $v); }
class P1 { public int $i = 0; public ?float $f = null; public int|string $u = 0; public self|null $s = null; } $p = new P1;
foreach (['i' => '12', 'f' => 3, 'u' => 2.0, 's' => $p] as $k => $v) { $p->$k = $v; } var_dump($p->i, $p->f, $p->u, $p->s === $p);
foreach ([['i', 'x'], ['i', null], ['i', 1.5], ['f', 'q'], ['s', new stdClass], ['u', []]] as [$k, $v]) { try { $p->$k = $v; var_dump($p->$k); } catch (TypeError $e) { echo $e->getMessage(), "\n"; } }
function r(): int { return "7"; } function rn(): ?string { return 5; } function rv(): void { return; } function nr(): int {} t('r'); t('rn'); t('rv'); t('nr');
function va(int ...$n) { return array_sum($n); } t('va', 1, '2', 3.0); t('va', 1, 'x'); function dn(int $a, $b = 2, int ...$c) { return [$a, $b, $c]; } t('dn');
function u1(bool|callable|object $x, iterable|int|null $y, null|string $z, float|Countable|array|string $w, ?iterable $v) {}
foreach ((new ReflectionFunction("u1"))->getParameters() as $p) { $t = $p->getType(); echo $t, " "; if ($t instanceof ReflectionUnionType) foreach ($t->getTypes() as $s) echo $s->getName(), $s->allowsNull() ? "? " : " "; echo "\n"; }
