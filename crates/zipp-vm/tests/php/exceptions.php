<?php
class MyEx extends InvalidArgumentException { protected $extra = 'x'; function __construct($m, private $more = 5) { parent::__construct($m, 42); } function more() { return $this->more; } }
function thrower($x) {
    throw new MyEx("m$x");
}
class K { function run() { thrower(1); } static function st() { (new K)->run(); } function __toString() { return 'k'; } }
try { K::st(); } catch (Exception $e) {
    echo get_class($e), $e->getLine(), basename($e->getFile()) === basename(__FILE__) ? 'same' : 'other', $e->getCode(), $e->more(), "\n";
    foreach ($e->getTrace() as $f) echo $f['line'], ' ', $f['class'] ?? '', $f['type'] ?? '', $f['function'], "\n";
}
function f2() { return 1 % 0; }
try { f2(); } catch (DivisionByZeroError $e) { echo $e->getLine(), $e->getTrace()[0]['function'], "\n"; }
try { try { throw new Exception('a'); } finally { echo "finally\n"; } } catch (Exception $e) { $w = new RuntimeException('b', 3, $e); echo $w->getPrevious()->getMessage(), $w->getPrevious() === $e ? 1 : 0, "\n"; }
try { hash('nope', 'x'); } catch (ValueError $e) { echo get_class($e), ' ', $e->getMessage(), ' ', $e->getLine(), "\n"; }
try {
    strlen(
        nofunction()
    );
} catch (Error $e) { echo $e->getMessage(), $e->getLine(), "\n"; }
function fin() { try { return 'try'; } finally { echo 'F '; } } echo fin(), "\n"; function fin2() { try { throw new Exception; } catch (Exception) { return 'c'; } finally { return 'f'; } } echo fin2(), "\n"; function fin3() { foreach ([1, 2, 3] as $i) { try { continue; } finally { echo $i; } } echo "\n"; } fin3();
class T2 extends Exception { public function __toString(): string { return 'custom'; } } echo new T2, "\n"; $e = new ErrorException('m', 1, E_WARNING, 'file.php', 7); echo $e->getSeverity(), $e->getFile(), $e->getLine(), "\n";
set_error_handler(function ($no, $msg) { echo "handler: $msg\n"; return true; }); trigger_error('boo', E_USER_WARNING); restore_error_handler();
try { (function (int $a) {})('x'); } catch (TypeError $e) { echo $e->getLine(), "\n"; } $l = __LINE__; $x = new Exception(
    'multi'); echo $x->getLine() - $l, "\n";
$gen = (function () { yield 1; throw new LogicException('g'); })(); try { foreach ($gen as $_); } catch (LogicException $e) { echo $e->getMessage(), $e->getLine(), "\n"; }
