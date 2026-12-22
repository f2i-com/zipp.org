<?php
namespace N { class P { public $a = 1; protected $b = [1.0]; private ?P $c = null; public $n = null; } enum E: string { case A = 'x'; } class Q extends P { private $c = 'q'; public $z = -1; } }
namespace { ob_start(fn($s) => preg_replace('/#\d+ \(/', '# (', $s));
error_reporting(0);
var_export([new N\P, N\E::A, (object)['x' => 1, 'y y' => [true, null]], [], [[]], new N\Q, 'a\'b\\c' . "\0" . 'd', 1.0, -0.0, 1e100, NAN, -INF, PHP_INT_MIN, "multi\nline", 5 => 'k', 'q\'k' => 1, new ArrayObject([1])]); echo "\n";
var_dump(new N\P, N\E::A, [1 => 'a', 'k' => [1.5, null]], new N\Q); print_r([new N\P, N\E::A, 'k' => [], null, false, 1.0, new N\Q]); echo print_r(null, true), print_r(1.0, true), "\n";
echo serialize([1, 1.5, true, null, 'é', ['a' => 1], new N\P, N\E::A]), "\n"; $r = unserialize(serialize([new N\Q, N\E::A])); var_dump($r[1] === N\E::A, $r[0] == new N\Q); var_dump(unserialize('x'), unserialize('i:5;'), unserialize('a:1:{i:0;O:8:"stdClass":1:{s:1:"a";i:1;}}'));
$a = [1]; $a['r'] = &$a[0]; var_dump($a); $o = new stdClass; $o->self = $o; var_dump($o); print_r($o); class S1 { public $a = 1; public $b = 2; function __sleep() { return ['b']; } function __wakeup() { echo "wake\n"; } } echo $s = serialize(new S1), "\n"; unserialize($s);
class S2 { public $d; function __serialize(): array { return ['k' => 5]; } function __unserialize(array $x): void { $this->d = $x; } } echo $s = serialize(new S2), "\n"; echo json_encode(unserialize($s)), "\n";
}
