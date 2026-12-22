<?php
enum S: string { case H = 'h'; case K = self::P . 'k'; const D = self::H; const P = 'p'; const ALL = [self::H, self::K]; static function d() { return self::D; } }
echo S::D->value, S::K->value, count(S::ALL), S::d()->name, S::from('pk')->name, "\n";
class A { const X = 1; const Y = self::X + 1; const Z = B::Q; public $p = self::Y; public $e = S::H; static $s = [self::X => 'x', 'z' => B::Q]; const N = __CLASS__ . '::' . self::class; }
class B { const Q = 'q'; public $late = LATE; }
echo A::Y, A::Z, (new A)->p, (new A)->e->name, json_encode(A::$s), A::N, "\n";
define('LATE', 'late'); echo (new B)->late, "\n";
class Bad { const BAD = Bad::NOPE; const L1 = self::L2; const L2 = self::L1; }
foreach (['Bad::BAD', 'Bad::L1', 'B::NONE', 'Nope::X'] as $c) { try { echo constant($c); } catch (Error $e) { echo $e->getMessage(), "\n"; } }
class C extends A { const X = 10; } echo C::Y, C::X, constant('C::X'), defined('C::Y') ? 'd' : 'u', defined('C::W') ? 'd' : 'u', "\n";
interface I { const K = self::J . '!'; const J = 'j'; } class D implements I { const V = self::K . parent2::class; } echo D::K, D::V, D::J, "\n";
abstract class Ab { const NAME = 'ab'; static function n() { return static::NAME; } } class Ac extends Ab { const NAME = 'ac'; } echo Ab::n(), Ac::n(), "\n";
function dflt($a = A::Y * 2, $b = S::H, $c = new B, $d = PHP_INT_MAX) { return [$a, $b->name, $c->late, $d]; } echo json_encode(dflt()), "\n";
$name = 'X'; echo A::{$name}, "\n"; class E1 { static $n = 0; static $list = [E2::V]; } class E2 { const V = 2; } E1::$n++; E1::$list[] = 3; echo E1::$n, json_encode(E1::$list), "\n";
define('DYN', 'q'); class Typed { const float F = 5; const int|string U = 'a'; const ?array N = null; const float SUM = self::F + 1; const int BAD = DYN; } var_dump(Typed::F, Typed::U, Typed::N, Typed::SUM);
try { echo Typed::BAD; } catch (TypeError $e) { echo $e->getMessage(), "\n"; }
