<?php
class G { function __get($n) { echo "get $n;"; return 5; } }
class I { function __isset($n) { echo "isset $n;"; return $n === 'a'; } function __get($n) { echo "get $n;"; return $n === 'a' ? 0 : 5; } }
$g = new G; $i = new I; var_dump(empty($g->x), $g->x ?? 'd', isset($g->x), empty($i->a), empty($i->b), $i->a ?? 'd', $i->b ?? 'd', isset($i->a->q), isset($i->b->q), isset($g->x->y), empty($g->x->y), $g->x['k'] ?? 'dd', isset($g->x['k']), isset($i->b['k']));
class A implements ArrayAccess { function offsetExists($o): bool { echo "exists $o;"; return $o !== 'n'; } function offsetGet($o): mixed { echo "oget $o;"; return $o === 'z' ? 0 : [1]; } function offsetSet($o, $v): void {} function offsetUnset($o): void {} }
$a = new A; var_dump(empty($a['z']), empty($a['n']), empty($a['k']), $a['n'] ?? 'd', $a['z'] ?? 'd', isset($a['k'][0]), isset($a['n'][0]), empty($a['k'][5]), isset($a['z']));
