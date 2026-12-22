<?php
// broad probe of builtins that take callbacks/objects/edge args
class A implements ArrayAccess, IteratorAggregate, Countable { private $d = []; function offsetExists($o): bool { return isset($this->d[$o]); } function offsetGet($o): mixed { return $this->d[$o] ?? null; } function offsetSet($o, $v): void { if ($o === null) $this->d[] = $v; else $this->d[$o] = $v; } function offsetUnset($o): void { unset($this->d[$o]); } function getIterator(): Iterator { return new ArrayIterator($this->d); } function count(): int { return count($this->d); } }
$a = new A; $a[] = 1; $a['x'] = ['p' => ['q' => 5]]; $a['n'] = null; echo count($a), json_encode(iterator_to_array($a)), "\n";
var_dump(isset($a['x']['p']['q']), isset($a['x']['p']['z']), $a['x']['p']['q'] ?? 'no', $a['zz']['p'] ?? 'no', empty($a['x']['p']['z']), empty($a['n']), isset($a['n']), array_key_exists('x', ['x' => null]));
unset($a['x']); var_dump(isset($a['x'])); foreach ($a as $k => $v) echo $k, '=>', json_encode($v), ' '; echo "\n";
$s = 'hello'; var_dump(isset($s[1]), isset($s[10]), isset($s['1']), isset($s['1x']), isset($s['x']), isset($s[1.0]), $s[10] ?? 'd', empty($s[0]), isset($s[0][0]), isset($s[0][1]), $s[-1]);
