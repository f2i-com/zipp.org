<?php
error_reporting(0);
// Property reads and writes from every kind of scope.
function t(callable $f) { try { $r = $f(); echo json_encode($r, JSON_PRESERVE_ZERO_FRACTION), "\n"; } catch (Throwable $e) { echo get_class($e), ": ", $e->getMessage(), "\n"; } }

class A {
    private $x = 1; protected $y = 2; public $z = 3; private int $n = 4; private ?A $next = null; private float $f = 1.5;
    private array $list = [1, 2]; private string $s = "ab"; private bool $b = false; public ?float $pf = null; public float $pg = 0.5;
    function get() { return [$this->x, $this->y, $this->z, $this->n, $this->f, $this->list, $this->s, $this->b]; }
    function set($v) { $this->x = $v; $this->n = 5; $this->f = 2; $this->s = "q"; $this->b = true; $this->list[] = 3; $this->list['k'] = 4; return $this; }
    function other(A $o) { $o->x = "o"; $o->n += 10; $o->f *= 2; $o->next = $this; $o->list[] = 9; return [$o->x, $o->n, $o->f, $o->next === $this, $o->list]; }
    function badInt($v) { $this->n = $v; return $this->n; }
    function clos() { return function ($k) { return [$this->x, $this->y, $this->z, $this->n]; }; }
    function arrow() { return fn() => [$this->x, $this->y, $this->z]; }
    function setc() { return function ($v) { $this->x = $v; $this->y = $v; $this->n++; return [$this->x, $this->y, $this->n]; }; }
    static function peek($o) { return $o->x; }
    static function poke($o, $v) { $o->x = $v; return $o->x; }
    function isx() { return [isset($this->x), isset($this->next), isset($this->nope), $this->next ?? 'd', $this->x ?? 'd', $this->nope ?? 'd']; }
    function unsetx() { unset($this->x); return isset($this->x); }
}
class B extends A {
    public $x = "bx";                       // apart from the parent's private $x
    protected $y = "by";
    function sub() { return [$this->x, $this->y, $this->z]; }
    function subset() { $this->x = "s"; $this->y = 7; $this->z = [1]; return [$this->x, $this->y, $this->z]; }
}
class C extends A { function mine() { return $this->x ?? 'none'; } function mk() { $this->x = 'dyn'; return [$this->x, $this->get()[0]]; } }

t(fn() => (new A)->get());
t(fn() => (new A)->set(2.5)->get());
t(fn() => (new A)->set([1])->get());
t(fn() => (new A)->other(new A));
t(fn() => (new A)->other(new B));
t(fn() => (new A)->badInt("12"));
t(fn() => (new A)->badInt("zz"));
t(fn() => (new A)->badInt(1.0));
t(fn() => (new A)->badInt(null));
t(fn() => (new A)->clos()(1));
t(fn() => (new A)->arrow()());
t(fn() => (new B)->clos()(1));
t(fn() => (new B)->arrow()());
t(fn() => (new A)->setc()(8));
t(fn() => (new B)->setc()(8));
t(fn() => (new A)->isx());
t(fn() => (new A)->unsetx());
t(fn() => (new B)->sub());
t(fn() => (new B)->get());
t(fn() => (new B)->subset());
t(fn() => (new B)->x);
t(fn() => (new B)->y);
t(fn() => (new A)->x);
t(fn() => (new A)->y);
t(fn() => (new A)->z);
t(function () { $a = new A; $a->x = 1; });
t(function () { $a = new A; $a->y = 1; });
t(function () { $a = new A; $a->z = "zz"; $a->z .= "!"; return $a->z; });
t(function () { $a = new A; $a->pf = 3; $a->pg = 4; return [$a->pf, $a->pg]; });
t(function () { $a = new A; $a->pf = 3.5; $a->pf = 7; $a->pg = "8"; return [$a->pf, $a->pg]; });
t(function () { $a = new A; $a->pg = "x"; });
t(fn() => A::peek(new B));
t(fn() => A::peek(new A));
t(fn() => A::poke(new B, 5));
t(fn() => (new C)->mine());
t(fn() => (new C)->mk());
t(function () { $c = new C; $c->x = 9; return [$c->x, $c->get()[0], A::peek($c), A::poke($c, 3), $c->x]; });

// Closures bound elsewhere.
class P { private $x = "P.x"; protected $y = "P.y"; public $z = "P.z"; private $only = 1; }
t(fn() => Closure::bind(function () { return [$this->x, $this->y, $this->z]; }, new P, P::class)());
t(fn() => Closure::bind(function () { return $this->x; }, new P, null)());
t(fn() => (new A)->clos()->bindTo(new P)(1));
t(fn() => (new A)->clos()->call(new P, 1));
t(fn() => Closure::bind((new A)->arrow(), new P, P::class)());
t(fn() => Closure::bind(fn($o) => $o->x, null, P::class)(new P));
t(fn() => Closure::bind(fn($o) => $o->x, null, P::class)(new A));
class Q extends P { public $x = "Q.x"; public $only2 = 2; }
t(fn() => Closure::bind(fn($o) => $o->x, null, P::class)(new Q));
t(fn() => Closure::bind(fn($o) => $o->x, null, Q::class)(new Q));

// Traits.
trait T { private $tp = "tp"; protected $tq = "tq"; public $tr = "tr"; function tget() { return [$this->tp, $this->tq, $this->tr, $this->own ?? null]; } function tset($v) { $this->tp = $v; $this->tq = $v; $this->own = $v; return $this->tget(); } }
class U { use T; private $own = "own"; function uget() { return [$this->tp, $this->tq, $this->tr, $this->own]; } }
class V extends U { public $tp = "V.tp"; public $own = "V.own"; }
t(fn() => (new U)->tget()); t(fn() => (new U)->uget()); t(fn() => (new U)->tset(5)); t(fn() => (new V)->tget());
t(fn() => (new V)->uget()); t(fn() => (new V)->tset(6)); t(fn() => (new V)->tp); t(fn() => (new U)->tp);

// Uninitialized, readonly, hooks, asymmetric, magic.
class W { public int $u; public private(set) int $a = 1; protected(set) string $b = "b"; public readonly int $r; function __construct() { $this->r = 7; } function w() { $this->a = 2; $this->a++; $this->b = "c"; return [$this->a, $this->b, $this->r]; } function rr() { $this->r = 8; } }
t(fn() => (new W)->u); t(fn() => (new W)->w()); t(fn() => (new W)->rr()); t(function () { $w = new W; $w->a = 3; }); t(function () { $w = new W; $w->b = "3"; });
t(function () { $w = new W; $w->u = 3; $w->u += 4; return $w->u; }); t(function () { $w = new W; $w->r = 1; }); t(function () { $w = new W; return $w->a; });
class H { public int $n = 1 { get => $this->n * 2; set(int $v) { $this->n = $v + 1; } } public string $full { get => "f" . $this->n; } function m() { $this->n = 5; return [$this->n, $this->full]; } }
t(fn() => (new H)->m()); t(function () { $h = new H; $h->n = 8; return [$h->n, $h->full, isset($h->full)]; });
class M { private $d = ['q' => 1]; private $hid = 5; function __get($n) { echo "get($n) "; return $this->d[$n] ?? null; } function __set($n, $v) { echo "set($n) "; $this->d[$n] = $v; } function __isset($n) { echo "isset($n) "; return isset($this->d[$n]); } function __unset($n) { echo "unset($n) "; unset($this->d[$n]); } function in() { return $this->hid; } }
t(function () { $m = new M; $m->a = 1; $m->a += 2; return [$m->a, $m->q, $m->zz, isset($m->a), isset($m->zz), $m->a ?? 'd', $m->zz ?? 'd', $m->hid, $m->in()]; });
t(function () { $m = new M; $m->nn ??= 5; return $m->nn; });
t(function () { $m = new M; return [empty($m->q), empty($m->zz)]; });

// References held by properties, and clones.
t(function () { $a = new A; $v = 1; $a->z = &$v; $v = 2; $r = [$a->z]; $a->z = 3; $r[] = $v; $c = clone $a; $c->z = 4; $r[] = $v; $r[] = $a->z; unset($v); $a->z = 5; $r[] = $a->z; $r[] = $c->z; return $r; });
t(function () { $a = new A; foreach ([1, 2] as $i) { $q = &$a->z; $q = $i * 10; unset($q); } return $a->z; });
t(function () { $o = new stdClass; $o->a = 1; $o->b = 1.5; $o->c = "s"; $o->a = "t"; $o->b = null; $o->c = [1]; $o->c[] = 2; $o->{'d e'} = 1; return [$o, $o->a, $o->b, $o->c, $o->{'d e'}]; });
t(function () { $o = null; return $o?->x?->y; });
t(function () { $o = new stdClass; $o->p = new stdClass; $o->p->q = 5; $o->p->q++; ++$o->p->q; $o->p->q -= 0.5; return [$o->p->q--, $o->p->q, -$o->p->q]; });
t(function () { $o = null; $o->x = 1; });
t(function () { $o = "str"; $o->x = 1; });
t(function () { $o = [1]; return $o->x ?? 'none'; });
enum E: string { case X = 'x'; public static function f() { return [self::X->value, self::X->name]; } function g() { return $this->value; } }
t(fn() => [E::X->value, E::f(), E::X->g()]);
t(function () { $e = E::X; $e->value = 'q'; });
t(function () { $e = E::X; $e->foo = 'q'; });
class Sh { public static int $c = 0; public int $i = 0; public $any; function run() { for ($k = 0; $k < 300; $k++) { $this->i += $k; self::$c++; $this->any = $k % 3 ? $this : ($k % 2 ? null : [1, $k]); } return [$this->i, self::$c, is_array($this->any)]; } }
t(fn() => (new Sh)->run());
