<?php
error_reporting(0);
// Closure binding: scope, $this, static closures, call().
function t(callable $f) { try { $r = $f(); echo json_encode($r), "\n"; } catch (Throwable $e) { echo get_class($e), ": ", $e->getMessage(), "\n"; } }
class A { private $x = 'A.x'; public $p = 'A.p'; function c() { return function () { return [$this->x ?? 'none', self::class, static::class, isset($this)]; }; }
  function s() { return static function () { return [isset($this), self::class, static::class]; }; }
  function arrow() { return fn() => $this->x; }
  private function priv() { return 'priv'; } function pc() { return $this->priv(...); } static function sm() { return 'sm:' . static::class; } }
class B extends A { private $x = 'B.x'; }
class P { private $x = 'P.x'; public $p = 'P.p'; }
$top = function () { return [isset($this) ? get_class($this) : null, isset($this) ? $this->p : null]; };
$topx = function () { return $this->x; };
$fn = fn() => $this->x;
t(fn() => (new A)->c()());
t(fn() => (new A)->c()->bindTo(new B)());
t(fn() => (new A)->c()->bindTo(new P)());
t(fn() => (new A)->c()->bindTo(new P, P::class)());
t(fn() => (new A)->c()->bindTo(new P, 'static')());
t(fn() => (new A)->c()->bindTo(new B, B::class)());
t(fn() => (new A)->c()->bindTo(new B, new P)());
t(fn() => (new A)->arrow()->bindTo(new B)());
t(fn() => (new A)->arrow()->bindTo(new B, B::class)());
t(fn() => (new A)->s()());
t(fn() => (new A)->s()->bindTo(new B));
t(fn() => (new A)->s()->bindTo(null, B::class)());
t(fn() => $top());
t(fn() => $top->bindTo(new A)());
t(fn() => $topx->bindTo(new A)());
t(fn() => $topx->bindTo(new A, A::class)());
t(fn() => $topx->bindTo(new A, 'A')());
t(fn() => $topx->call(new A));
t(fn() => $topx->call(new P));
t(fn() => $topx->call(new B));
t(fn() => Closure::bind($topx, new A)());
t(fn() => Closure::bind($topx, new A, A::class)());
t(fn() => Closure::bind($topx, new P, new P)());
t(fn() => Closure::bind($topx, null, P::class)());
t(fn() => Closure::bind(static fn() => self::class, null, P::class)());
t(fn() => (new A)->pc()());
t(fn() => $topx->bindTo(new A, 'NoSuch'));
t(fn() => $fn->bindTo(new P, P::class)());
t(fn() => (new A)->c()->call(new B));
t(function () { $c = function ($k) { return $this->x . $k; }; $d = Closure::bind($c, new A, A::class); return [$d(1), $d->bindTo(new B)(2)]; });
t(fn() => (function () { return static::class; })->bindTo(new B, A::class)());
t(fn() => Closure::fromCallable('strtoupper')('abc'));
t(fn() => Closure::fromCallable([new B, 'c'])()());
t(fn() => Closure::fromCallable('B::sm')());
t(fn() => (B::sm(...))());
