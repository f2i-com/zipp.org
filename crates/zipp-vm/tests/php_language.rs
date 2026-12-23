//! Differential PHP 8.x language conformance tests.
//!
//! Each case runs through ZIPP's PHP frontend on the shared JS VM, verifies
//! exact expected stdout bytes, AND — when local `php` is available on PATH —
//! verifies byte-for-byte parity with PHP 8.4!
#![cfg(feature = "php")]

use std::process::Command;
use zipp_vm::frontend::{compile_php_program, PhpProgramConfig};

fn run_zipp_php(source: &str) -> String {
    let mut compiled = compile_php_program(
        source,
        PhpProgramConfig {
            file: "test.php".to_owned(),
            base_dir: ".".to_owned(),
            allow_native_fs: false,
            stream_stdout: false,
            ..Default::default()
        },
    )
    .expect("PHP source should compile");
    let res = compiled.state_mut().run_init();
    let bytes = compiled.state_mut().take_php_output();
    assert!(
        res.is_ok(),
        "unexpected PHP runtime error: {:?}\npartial output: {}\nsource:\n{source}",
        res.err(),
        String::from_utf8_lossy(&bytes)
    );
    String::from_utf8(bytes).expect("output should be valid UTF-8")
}

fn run_system_php(source: &str) -> Option<String> {
    let mut cmd = Command::new("php");
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().ok()?;
    use std::io::Write;
    child.stdin.take().unwrap().write_all(source.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "system php failed ({:?}):\nstderr: {}\nstdout: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout),
    );
    Some(String::from_utf8(out.stdout).expect("system php output UTF-8"))
}

fn system_php_version_id() -> Option<u32> {
    static VERSION: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *VERSION.get_or_init(|| {
        let out = Command::new("php")
            .args(["-r", "echo PHP_VERSION_ID;"])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        String::from_utf8(out.stdout).ok()?.trim().parse().ok()
    })
}

fn check_case(name: &str, source: &str, expected: &str) {
    check_case_min_php(name, source, expected, 80000);
}

fn check_case_min_php(name: &str, source: &str, expected: &str, min_php_version: u32) {
    let got = run_zipp_php(source);
    assert_eq!(
        got, expected,
        "[{name}] ZIPP PHP output mismatch\n--- got ---\n{got}\n--- expected ---\n{expected}"
    );
    if system_php_version_id().is_some_and(|v| v >= min_php_version) {
        if let Some(sys) = run_system_php(source) {
            assert_eq!(
                got, sys,
                "[{name}] ZIPP PHP diverged from system php\n--- zipp ---\n{got}\n--- php ---\n{sys}"
            );
        }
    }
}

#[test]
fn recursive_conditional_returns_and_child_bailouts() {
    check_case(
        "recursive_conditional_returns",
        r#"<?php
function branch(int $n): int {
    return $n < 2 ? $n : branch($n - 1) + branch($n - 2);
}
function step(int $n, int $a): int {
    return $n > 0 ? step($n - 1, $a + $n) : $a;
}
function overflow(int $n): int {
    // The middle arm exceeds the recursive integer bound. Its caller must
    // re-evaluate the full PHP expression before selecting a branch.
    return $n < 1 ? 1073740000 : ($n < 2 ? overflow(0) + 2000 : (overflow(1) > 0 ? 2 : 3));
}
echo branch(16), '|', step(7, 12), '|', overflow(1), '|', overflow(2), "\n";
"#,
        "987|40|1073742000|2\n",
    );
}

#[test]
fn html_templates_and_echo() {
    check_case(
        "html_templates",
        r#"<h1>Hello</h1><?php $name = "ZIPP"; ?>
<p>Welcome <?= $name ?>!</p>
<?php if (true): ?>
<span>OK</span>
<?php endif; ?>"#,
        "<h1>Hello</h1><p>Welcome ZIPP!</p>\n<span>OK</span>\n",
    );
}

#[test]
fn scalars_64bit_int_and_php8_comparisons() {
    check_case(
        "scalars_and_comparisons",
        r#"<?php
$big = 9007199254740993; // beyond f64 2^53 safe integer!
echo $big, "\n";
echo ($big === 9007199254740992 ? "eq" : "ne"), "\n";
echo (is_int(4 / 2) ? "int" : "float"), " ", (is_float(5 / 2) ? "float" : "int"), "\n";
echo (1 === 1.0 ? "T" : "F"), " ", (1 == 1.0 ? "T" : "F"), "\n";
echo (0 == "foobar" ? "T" : "F"), " ", (42 == "42" ? "T" : "F"), "\n";
echo (bool)"0" ? "T" : "F", " ", (bool)[] ? "T" : "F", " ", (bool)"1" ? "T" : "F", "\n";
echo (1 <=> 2), " ", (2 <=> 2), " ", (3 <=> 2), "\n";
echo -2 ** 2, "\n";
echo "a" . (1 + 2) . "b\n";
"#,
        "9007199254740993\nne\nint float\nF T\nF T\nF F T\n-1 0 1\n-4\na3b\n",
    );
}

#[test]
fn cow_arrays_and_references() {
    check_case(
        "cow_arrays_and_refs",
        r#"<?php
$a = [10, 20, "x" => 30];
$b = $a;
$b[] = 40;
$b["x"] = 99;
echo implode(",", $a), "|", implode(",", $b), "\n";

function addItem(array $arr): array {
    $arr[] = 999;
    return $arr;
}
$c = addItem($a);
echo count($a), " ", count($c), "\n";

// Nested CoW path mutation
$nested = ["user" => ["tags" => ["a"]]];
$copy = $nested;
$copy["user"]["tags"][] = "b";
echo implode(",", $nested["user"]["tags"]), "|", implode(",", $copy["user"]["tags"]), "\n";

// Pass-by-reference & variable aliasing
function swap(int &$x, int &$y): void {
    $t = $x; $x = $y; $y = $t;
}
$p = 1; $q = 2;
swap($p, $q);
echo "$p,$q\n";

$items = [3, 1, 2];
sort($items);
echo implode("-", $items), "\n";

// Foreach by reference
$nums = [1, 2, 3];
foreach ($nums as &$n) {
    $n *= 10;
}
unset($n);
echo implode(",", $nums), "\n";
"#,
        "10,20,30|10,20,99,40\n3 4\na|a,b\n2,1\n1-2-3\n10,20,30\n",
    );
}

#[test]
fn closures_arrows_named_args_and_match() {
    check_case(
        "closures_arrows_match",
        r#"<?php
$factor = 3;
$mul = fn(int $x): int => $x * $factor;
echo $mul(7), "\n";

$count = 0;
$inc = function (int $step = 1) use (&$count): int {
    $count += $step;
    return $count;
};
echo $inc(), " ", $inc(step: 5), " ", $count, "\n";

function greet(string $who, string $prefix = "Hello", string $punct = "!"): string {
    return "$prefix, $who$punct";
}
echo greet(punct: "?", who: "PHP"), "\n";

foreach ([200, 201, 404, 500] as $code) {
    $label = match ($code) {
        200, 201 => "ok",
        404 => "missing",
        default => "err",
    };
    echo "$code:$label ";
}
echo "\n";

// Destructuring
[$first, , $third] = [10, 20, 30];
["id" => $id, "name" => $nm] = ["id" => 7, "name" => "Ada"];
echo "$first-$third-$id-$nm\n";
"#,
        "21\n1 6 6\nHello, PHP?\n200:ok 201:ok 404:missing 500:err \n10-30-7-Ada\n",
    );
}

#[test]
fn oop_traits_enums_lsb_magic_and_exceptions() {
    check_case(
        "oop_modern_php8",
        r#"<?php
namespace App\Demo;

interface Describable {
    public function describe(): string;
}

trait Timestamped {
    public function tag(): string {
        return "[" . static::kind() . "]";
    }
}

enum Role: string {
    case Admin = 'admin';
    case User = 'user';
    public function isPriv(): bool {
        return $this === self::Admin;
    }
}

class Entity implements Describable {
    use Timestamped;
    public static function kind(): string { return "entity"; }
    public function __construct(
        protected readonly string $name,
        private Role $role = Role::User,
    ) {}
    public function describe(): string {
        return $this->tag() . " " . $this->name . ":" . $this->role->value;
    }
}

class Account extends Entity {
    public static function kind(): string { return "account"; }
}

$acc = new Account("Alice", Role::from("admin"));
echo $acc->describe(), "\n";
echo ($acc instanceof Describable ? "yes" : "no"), " ", (Role::Admin->isPriv() ? "priv" : "std"), "\n";

// Try/catch/finally with union catch
try {
    throw new \InvalidArgumentException("bad input", 42);
} catch (\RuntimeException|\InvalidArgumentException $e) {
    echo "caught:" . $e->getMessage() . ":" . $e->getCode() . "\n";
} finally {
    echo "finally\n";
}
"#,
        "[account] Alice:admin\nyes priv\ncaught:bad input:42\nfinally\n",
    );
}

#[test]
fn generators_strings_json_pcre_and_output_buffering() {
    check_case(
        "gen_stdlib_ob",
        r#"<?php
function rangeGen(int $n): Generator {
    for ($i = 1; $i <= $n; $i++) {
        yield "k$i" => $i * $i;
    }
    return "done";
}
$g = rangeGen(3);
foreach ($g as $k => $v) {
    echo "$k=$v ";
}
echo $g->getReturn(), "\n";

// Binary-safe string length on UTF-8 + mb_strlen
$utf = "café";
echo strlen($utf), " ", mb_strlen($utf), "\n";

// JSON round-trip
$data = ["ok" => true, "nums" => [1, 2, 3], "name" => "zipp/php"];
$json = json_encode($data, JSON_UNESCAPED_SLASHES);
echo $json, "\n";
$dec = json_decode($json, true);
echo $dec["name"], ":", array_sum($dec["nums"]), "\n";

// PCRE
$m = [];
preg_match('/^\/users\/(?P<id>\d+)$/', '/users/42', $m);
echo "id=" . $m['id'] . "\n";
echo preg_replace('/\d+/', '#', 'a1b22c333'), "\n";

// Output buffering
ob_start();
echo "buffered-";
echo sprintf("%03d", 7);
$captured = ob_get_clean();
echo "OUT:$captured\n";
"#,
        "k1=1 k2=4 k3=9 done\n5 4\n{\"ok\":true,\"nums\":[1,2,3],\"name\":\"zipp/php\"}\nzipp/php:6\nid=42\na#b#c#\nOUT:buffered-007\n",
    );
}

#[test]
fn control_flow_break_levels_static_global_and_dynamic_scope() {
    check_case(
        "control_flow_and_scoping",
        r#"<?php
// Multi-level break 2 and continue 2
$out = [];
for ($i = 0; $i < 4; $i++) {
    for ($j = 0; $j < 4; $j++) {
        if ($j === 1) continue 2;
        if ($i === 2) break 2;
        $out[] = "$i:$j";
    }
}
echo implode(",", $out), "\n";

// Switch with fallthrough & default
foreach ([1, 2, 3, 9] as $x) {
    switch ($x) {
        case 1:
        case 2:
            echo "low ";
            break;
        case 3:
            echo "three ";
            break;
        default:
            echo "other ";
    }
}
echo "\n";

// Function static vars & global vars
$g = 100;
function counter(): int {
    static $n = 0;
    global $g;
    $n++;
    $g += $n;
    return $n;
}
echo counter(), ",", counter(), ",", counter(), "|g=$g\n";

// Dynamic scope: $$var, compact, extract
function dynScope(): string {
    $a = "alpha";
    $b = "beta";
    $name = "a";
    $arr = compact("a", "b");
    $extra = ["c" => "gamma"];
    extract($extra);
    return $$name . "-" . $arr["b"] . "-" . $c;
}
echo dynScope(), "\n";
"#,
        "0:0,1:0\nlow low three other \n1,2,3|g=106\nalpha-beta-gamma\n",
    );
}

#[test]
fn magic_methods_traits_conflicts_anon_class_and_reflection() {
    check_case(
        "magic_traits_reflection",
        r#"<?php
trait A {
    public function hi(): string { return "A"; }
}
trait B {
    public function hi(): string { return "B"; }
}

#[\Attribute]
class Route {
    public function __construct(public string $path) {}
}

#[Route('/items')]
class Bag {
    use A, B {
        B::hi insteadof A;
        A::hi as hiFromA;
    }
    private array $data = [];
    public function __set(string $k, mixed $v): void { $this->data[$k] = $v; }
    public function __get(string $k): mixed { return $this->data[$k] ?? null; }
    public function __call(string $m, array $args): string {
        return "$m(" . implode(",", $args) . ")";
    }
    public function __invoke(int $x): int { return $x + 1; }
    public function __toString(): string { return "Bag:" . count($this->data); }
}

$bag = new Bag();
$bag->foo = "bar";
echo $bag->foo, "|", $bag->hi(), "|", $bag->hiFromA(), "|", $bag->dyn(1, 2), "|", $bag(41), "|", (string)$bag, "\n";

// Anonymous class + first-class callable + nullsafe
$anon = new class(10) {
    public function __construct(public int $v) {}
    public function dbl(): int { return $this->v * 2; }
};
$fn = $anon->dbl(...);
$maybeNull = null;
echo $fn(), "|", ($maybeNull?->dbl() ?? "none"), "\n";

// Reflection + Attributes
$rc = new ReflectionClass(Bag::class);
$attrs = $rc->getAttributes(Route::class);
echo $rc->getShortName(), ":", $attrs[0]->newInstance()->path, "\n";
"#,
        "bar|B|A|dyn(1,2)|42|Bag:1\n20|none\nBag:/items\n",
    );
}

#[test]
fn stdlib_arrays_strings_urls_heredoc_and_strict_types() {
    check_case(
        "stdlib_deep",
        r#"<?php
declare(strict_types=1);

$nums = [5, 2, 8, 1, 9];
$evens = array_values(array_filter($nums, fn(int $n): bool => $n % 2 === 0));
$doubled = array_map(fn(int $n): int => $n * 2, $evens);
$sum = array_reduce($doubled, fn(int $acc, int $n): int => $acc + $n, 0);
echo implode(",", $doubled), "|sum=$sum\n";

$users = [
    ["id" => 1, "name" => "Ada", "score" => 90],
    ["id" => 2, "name" => "Linus", "score" => 95],
];
usort($users, fn(array $a, array $b): int => $b["score"] <=> $a["score"]);
echo implode(",", array_column($users, "name")), "\n";

// Heredoc + nowdoc + URL/base64/serialize
$who = "ZIPP";
$hd = <<<EOF
    Hello {$who}
    EOF;
$nd = <<<'EOF'
    Raw $who
    EOF;
echo $hd, "|", $nd, "\n";
echo base64_decode(base64_encode("hi\x00world")) === "hi\x00world" ? "binok" : "binfail", "\n";
echo http_build_query(["a" => "1 2", "b" => "x"]), "\n";
$u = parse_url("https://example.com:8080/api/v1?x=1#top");
echo $u["host"], ":", $u["port"], ":", $u["path"], "\n";
$s = serialize(["k" => [1, "two", true, null]]);
$u2 = unserialize($s);
echo $u2["k"][1], ":", count($u2["k"]), "\n";

// strict_types=1 enforces TypeError on string -> int
function takeInt(int $x): int { return $x; }
try {
    takeInt("123");
    echo "noerr\n";
} catch (TypeError $e) {
    echo "typeerr\n";
}
"#,
        "4,16|sum=20\nLinus,Ada\nHello ZIPP|Raw $who\nbinok\na=1+2&b=x\nexample.com:8080:/api/v1\ntwo:4\ntypeerr\n",
    );
}

#[test]
fn php83_84_syntax_hooks_asymmetric_vis_dynamic_const_new_chaining_and_goto() {
    check_case_min_php(
        "php83_84_modern_syntax",
        r#"<?php
class Box {
    public const int BASE = 10;
    public const int DOUBLED = self::BASE * 2;
    public static array $labels = [self::BASE => 'ten', self::DOUBLED => 'twenty'];

    public private(set) string $role = 'user';

    public string $fullName {
        get => $this->first . ' ' . $this->last;
        set(string $v) {
            [$this->first, $this->last] = explode(' ', $v, 2);
        }
    }

    public function __construct(
        private string $first = 'Ada',
        private string $last = 'Lovelace',
    ) {}

    public function promote(string $r): self {
        $this->role = $r;
        return $this;
    }
}

// PHP 8.3 dynamic class constant fetch + self:: static default
$k = 'DOUBLED';
echo Box::{$k}, '|', Box::$labels[20], "\n";

// PHP 8.4 parenthesis-less new chaining + property hooks + asymmetric visibility
$box = new Box()->promote('admin');
echo $box->role, '|', $box->fullName, "\n";
$box->fullName = 'Grace Hopper';
echo $box->fullName, "\n";
try {
    $box->role = 'hacker';
    echo "mutated\n";
} catch (Error $e) {
    echo "blocked\n";
}

// PHP 8.3 readonly anonymous class
$ro = new readonly class('locked') {
    public function __construct(public string $tag) {}
};
echo $ro->tag, "\n";

// Assignment precedence matching PHP 8.4 grammar
$a = true and false;
$x = false || $y = 42;
$r = 1 + $z = 5;
$m = !$q = 0;
echo json_encode([$a, $x, $y, $r, $z, $m, $q]), "\n";

// goto + labels (forward, loop, and try/finally unwind)
$log = [];
$n = 0;
loop_start:
$n++;
$log[] = "n$n";
if ($n < 3) goto loop_start;
try {
    $log[] = "try";
    goto after_try;
    $log[] = "dead";
} finally {
    $log[] = "fin";
}
after_try:
$log[] = "end";
echo implode(',', $log), "\n";
"#,
        "20|twenty\nadmin|Ada Lovelace\nGrace Hopper\nblocked\nlocked\n[true,true,42,6,5,true,0]\nn1,n2,n3,try,fin,end\n",
        80400,
    );
}

#[test]
fn reflection_di_container_closures_and_private_parent_dispatch() {
    check_case(
        "reflection_di_closures_parent_priv",
        r#"<?php
class Logger {
    public function tag(): string { return 'LOG'; }
}

class Service {
    public function __construct(
        private Logger $logger,
        private string $prefix = 'v1',
    ) {}
    public function info(string $msg): string {
        return $this->logger->tag() . ':' . $this->prefix . ':' . $msg;
    }
}

// Mini Laravel-style Reflection DI container
function make(string $cls): object {
    $rc = new ReflectionClass($cls);
    if (!$rc->isInstantiable()) throw new RuntimeException("Not instantiable: $cls");
    $ctor = $rc->getConstructor();
    if ($ctor === null) return $rc->newInstance();
    $args = [];
    foreach ($ctor->getParameters() as $p) {
        $ty = $p->getType();
        if ($ty instanceof ReflectionNamedType && !$ty->isBuiltin()) {
            $args[] = make($ty->getName());
        } elseif ($p->isDefaultValueAvailable()) {
            $args[] = $p->getDefaultValue();
        } else {
            throw new RuntimeException("Cannot resolve $" . $p->getName());
        }
    }
    return $rc->newInstanceArgs($args);
}

$svc = make(Service::class);
echo $svc->info('ok'), "\n";

// Closure::bind & Closure::fromCallable accessing private state (Composer/Macroable pattern)
class Vault {
    private string $secret = 'top-secret';
}
$v = new Vault();
$reader = Closure::bind(fn (): string => $this->secret, $v, Vault::class);
echo $reader(), "\n";
$fn = Closure::fromCallable([$svc, 'info']);
echo $fn('cb'), "\n";

// Parent private method invoked from parent method on subclass instance (Symfony Request pattern)
class BaseReq {
    private function checkInternal(): string { return 'base-priv'; }
    public function run(): string { return $this->checkInternal() . ':' . get_called_class(); }
}
class SubReq extends BaseReq {
    public function __call(string $m, array $a): string { return "magic:$m"; }
}
echo (new SubReq())->run(), "\n";

// func_get_args / func_num_args / func_get_arg
function variadicLegacy($first): string {
    return func_num_args() . ':' . func_get_arg(2) . ':' . implode('-', func_get_args());
}
echo variadicLegacy('a', 'b', 'c'), "\n";

// SPL ArrayObject & SplObjectStorage
$ao = new ArrayObject(['x' => 1, 'y' => 2]);
$ao['z'] = 3;
echo count($ao), ':', implode(',', iterator_to_array($ao)), "\n";
$store = new SplObjectStorage();
$store->attach($v, 'meta');
echo ($store->contains($v) ? 'has' : 'no'), ':', $store[$v], "\n";
"#,
        "LOG:v1:ok\ntop-secret\nLOG:v1:cb\nbase-priv:SubReq\n3:c:a-b-c\n3:1,2,3\nhas:meta\n",
    );
}

#[test]
fn framework_stdlib_pcre_possessive_unicode_ctype_mb_and_array84() {
    check_case_min_php(
        "framework_stdlib_and_pcre",
        r#"<?php
// Symfony RouteCompiler possessive quantifier `[^/]++` + `{...}sDu` delimiters
$m = [];
$ok = preg_match('{^/api/users/(?P<name>[^/]++)$}sDu', '/api/users/ada_lovelace', $m);
echo $ok, ':', $m['name'], "\n";

// preg_match_all initializes capturing group columns even on 0 matches (Laravel Route::compileParameterNames)
$m2 = [];
preg_match_all('/\{(.*?)\}/', '/static/path', $m2);
echo count($m2), ':', count($m2[1]), "\n";

// Laravel Str::slug Unicode property escapes `\pL` / `\pN`
$slug = strtolower(trim(preg_replace('/[^\-\pL\pN\s]+/u', '', 'Hello, Laravel 11!')));
$slug = preg_replace('/\s+/', '-', $slug);
echo $slug, "\n";

// PHP 8.4 array_* functions + ctype_* + mb_* + strtr + version_compare
$nums = [3, 7, 10, 14];
echo array_find($nums, fn ($n) => $n > 8), '|', array_find_key($nums, fn ($n) => $n > 8), "\n";
echo (array_any($nums, fn ($n) => $n % 2 === 0) ? 'Y' : 'N'),
     (array_all($nums, fn ($n) => $n > 0) ? 'Y' : 'N'),
     (array_is_list($nums) ? 'L' : 'M'), "\n";
echo strtr('hello {who}', ['{who}' => 'ZIPP']), '|',
     (ctype_alnum('abc123') ? '1' : '0'),
     (ctype_digit('42a') ? '1' : '0'), "\n";
echo implode('/', mb_split('[\s_]+', 'foo_bar baz')), '|',
     (version_compare('8.4.15', '8.4.1', '>=') ? 'ok' : 'no'), "\n";
"#,
        "1:ada_lovelace\n2:0\nhello-laravel-11\n10|2\nYYL\nhello ZIPP|10\nfoo/bar/baz|ok\n",
        80400,
    );
}

#[test]
fn fast_route_extended_skip_and_recursive_placeholders() {
    check_case(
        "fast_route_extended_skip_and_recursive_placeholders",
        r#"<?php
$var = '\{\s*([a-zA-Z_][a-zA-Z0-9_-]*)\s*(?::\s*([^{}]*(?:\{(?-1)\}[^{}]*)*))?\}';
$split = '~' . $var . '(*SKIP)(*F) | \[~x';
echo implode('|', preg_split($split, '/api/session')), "\n";
echo implode('|', preg_split($split, '/u/{id:[0-9]{1,3}}[/edit')), "\n";
echo preg_match('~' . $var . '(*SKIP)(*F) | \]~x', '/u/{id:[0-9]}'), "\n";
echo preg_replace('~\[ [^\]]* \] (*SKIP) # protected text
    (*FAIL)  # skip it
    | a ~x', 'X', 'a[aa]a'), "\n";
echo preg_replace('~a(*SKIP)(*F) # skip to end~x', 'X', 'ab'), "\n";
echo preg_replace('~[ ](*SKIP)(*F)|.~', 'X', 'a b'), "\n";
"#,
        "/api/session\n/u/{id:[0-9]{1,3}}|/edit\n0\nX[aa]X\nab\nX X\n",
    );
}

#[test]
fn slim_and_cakephp_framework_semantics() {
    check_case(
        "slim_and_cakephp_framework_semantics",
        r#"<?php
// 1. `new static::$prop()` + `$x instanceof static::$prop`
class TargetBox { public function hi(): string { return 'box-ok'; } }
abstract class BaseFactory {
    protected static string $cls;
    public static function make(): object {
        $o = new static::$cls();
        return ($o instanceof static::$cls) ? $o : throw new RuntimeException('bad');
    }
}
class BoxFactory extends BaseFactory { protected static string $cls = TargetBox::class; }
echo BoxFactory::make()->hi(), "\n";

// 2. Trait protected property owner rebinding + yield from in IteratorAggregate
trait HolderTrait {
    protected array $items = [];
    public function addItem(string $v): void { $this->items[] = $v; }
}
class Bag implements IteratorAggregate {
    use HolderTrait;
    public function getIterator(): Generator { yield from $this->items; }
}
$bag = new Bag();
$bag->addItem('a'); $bag->addItem('b');
echo implode(',', iterator_to_array($bag)), "\n";

// 3. Interface constant inheritance + callback builtin scope (`array_map([$this, 'protectedMethod'], ...)`)
interface StatusCodes { const FOUND = 1; }
class RouterBase implements StatusCodes {
    protected function wrap(string $s): string { return '[' . $s . ']'; }
    public function run(array $xs): string {
        return self::FOUND . ':' . implode(',', array_map([$this, 'wrap'], $xs));
    }
}
echo (new RouterBase())->run(['x', 'y']), "\n";

// 4. PCRE `(?-1)` recursion, `(*SKIP)(*F)`, `(?|...)` branch reset, trailing optional omission
$varRe = '\{\s*([a-zA-Z_][a-zA-Z0-9_-]*)\s*(?::\s*([^{}]*(?:\{(?-1)\}[^{}]*)*))?\}';
$segs = preg_split('~' . $varRe . '(*SKIP)(*F)|\[~x', '/u/{id:[0-9]{1,3}}[/opt');
echo count($segs), '|', $segs[0], '|', $segs[1], "\n";
preg_match_all('~' . $varRe . '~x', '/u/{name}/{id:[0-9]{1,3}}', $ms, PREG_SET_ORDER);
echo (isset($ms[0][2]) ? 'Y' : 'N'), '|', $ms[0][1], '|', $ms[1][1], ':', $ms[1][2], "\n";
preg_match('~^(?|/a/([^/]+)|/b/([0-9]+)())$~', '/a/foo', $m1);
preg_match('~^(?|/a/([^/]+)|/b/([0-9]+)())$~', '/b/42', $m2);
echo count($m1), ':', $m1[1], '|', count($m2), ':', $m2[1], "\n";

// 5. By-ref lvalue args on builtins (`array_unshift($r['pass'], ...)`, `sort($obj->list)`)
$r = ['pass' => ['two']];
array_unshift($r['pass'], 'one');
$s = new stdClass(); $s->list = [3, 1, 2];
sort($s->list);
echo implode('-', $r['pass']), '|', implode('-', $s->list), "\n";

// 6. First-class callable on array `[$obj, 'm'](...)` + ReflectionFunction + named arg unpack
class RuleProv {
    public function check(string $val, int $min, array $context = []): string {
        return $val . ':' . $min . ':' . ($context['tag'] ?? 'none');
    }
}
$cb = [new RuleProv(), 'check'](...);
$rparams = array_map(fn($p) => $p->getName(), (new ReflectionFunction($cb))->getParameters());
$callArgs = ['hello', 3, 'context' => ['tag' => 'ok']];
echo implode(',', $rparams), '|', $cb(...$callArgs), "\n";

// 7. SPL Iterators (`IteratorIterator`, `CallbackFilterIterator`, `LimitIterator`, `AppendIterator`)
$it1 = new ArrayIterator([1, 2, 3, 4, 5]);
$flt = new CallbackFilterIterator($it1, fn($v) => $v % 2 === 1);
$lim = new LimitIterator($flt, 1, 2);
$app = new AppendIterator();
$app->append($lim);
$app->append(new ArrayIterator([99]));
echo implode(',', array_values(iterator_to_array($app, false))), "\n";

// 8. Stream resources (`php://temp/maxmemory`, `fstat`, `get_resource_type`)
$fp = fopen('php://temp/maxmemory:1024', 'r+');
fwrite($fp, 'stream-data');
rewind($fp);
$st = fstat($fp);
echo get_resource_type($fp), '|', $st['size'], '|', stream_get_contents($fp), "\n";
fclose($fp);
"#,
        "box-ok\na,b\n1:[x],[y]\n2|/u/{id:[0-9]{1,3}}|/opt\nN|name|id:[0-9]{1,3}\n2:foo|3:42\none-two|1-2-3\nval,min,context|hello:3:ok\n3,5,99\nstream|11|stream-data\n",
    );
}

#[test]
fn jit_fast_int_overflow_and_fast_oop_parity() {
    check_case(
        "jit_fast_int_overflow_and_fast_oop_parity",
        r#"<?php
function sumTo(int $n): int {
    $t = 0;
    for ($i = 0; $i < $n; $i++) { $t += $i; }
    return $t;
}
function fibRec(int $n): int {
    if ($n < 2) return $n;
    return fibRec($n - 1) + fibRec($n - 2);
}
function doubleSteps(int $start, int $steps) {
    $x = $start;
    for ($i = 0; $i < $steps; $i++) { $x = $x + $x; }
    return $x;
}
function addTwo($a, $b) { return $a + $b; }

// Normal fast_int paths + coercion fallback + exact 64-bit/float overflow fallback!
echo sumTo(100), '|', fibRec(12), '|', addTwo("5", 7), "\n";
echo doubleSteps(1, 55), '|', gettype(doubleSteps(1, 55)), "\n";
$ov = addTwo(PHP_INT_MAX, 1);
echo gettype($ov), '|', ($ov > PHP_INT_MAX ? 'gt' : 'le'), "\n";
echo fibRec(-3), '|', sumTo(0), "\n";

// Fast `$this->prop`, monomorphic method calls, subclass override, private shadowing, and `&$this->prop` invalidation
class BaseCounter {
    public function __construct(public int $val = 0) {}
    public function inc(int $by): int { $this->val += $by; return $this->val; }
    public function get() { return $this->val; }
    private function secret(): string { return 'base-priv'; }
    public function callSecret(): string { return $this->secret(); }
}
class SubCounter extends BaseCounter {
    public function inc(int $by): int { $this->val += $by * 2; return $this->val; }
    public function secret(): string { return 'sub-pub'; }
}
$b = new BaseCounter(10);
$s = new SubCounter(10);
echo $b->inc(5), '|', $b->get(), '|', $s->inc(5), '|', $s->get(), "\n";
echo $b->callSecret(), '|', $s->callSecret(), '|', $s->secret(), "\n";
// Reference into fast property must invalidate direct `fp` shortcut cleanly!
$ref = &$b->val;
$ref = 100;
echo $b->inc(7), '|', $ref, "\n";

// Flattened `foreach` snapshot isolation + continue/break
$m = ['a' => 1, 'b' => 2, 'c' => 3, 'd' => 4];
$seen = [];
foreach ($m as $k => $v) {
    if ($k === 'b') continue;
    $m['z'] = 99;
    $seen[] = "$k=$v";
    if ($k === 'c') break;
}
echo implode(',', $seen), '|', count($m), "\n";
"#,
        "4950|144|12\n36028797018963968|integer\ndouble|le\n-3|0\n15|15|20|20\nbase-priv|base-priv|sub-pub\n107|107\na=1,c=3|5\n",
    );
}

#[test]
fn fast_jit_local_map_local_obj_and_lazy_builtins_parity() {
    check_case(
        "fast_jit_local_map_obj_lazy_builtins",
        r#"<?php
declare(strict_types=1);

// 1. LocalMap + ASCII string interpolation + strlen + count + foreach
function arrayWorkStr(int $n): int {
    $map = [];
    for ($i = 0; $i < $n; $i++) {
        $map["k$i"] = $i * 3 + 1;
    }
    $acc = count($map);
    foreach ($map as $k => $v) {
        $acc += $v + strlen($k);
    }
    return $acc;
}
function arrayWorkInt(int $n): int {
    $map = [];
    for ($i = 0; $i < $n; $i++) {
        $map[$i] = $i * 2;
    }
    $acc = 0;
    foreach ($map as $k => $v) {
        $acc += $k + $v;
    }
    return $acc + $map[3];
}
// Numeric string keys must coerce to int keys in PHP (declined by LocalMap non_int_key check!)
function numericStrKeys(int $n): string {
    $map = [];
    $map["0"] = $n;
    $map["01"] = $n + 1;
    $map["-5"] = $n + 2;
    $out = [];
    foreach ($map as $k => $v) {
        $out[] = gettype($k) . ':' . $k . '=' . $v;
    }
    return implode(',', $out);
}
// UTF-8 multi-byte strlen must keep exact byte length (declined by ASCII check!)
function utf8Len(int $n): int {
    $s = "café$n";
    return strlen($s);
}
// Overflow past 2^52 inside LocalMap value must bail cleanly to exact BigInt!
function arrayOverflow(int $base): int {
    $map = [];
    $map["k0"] = $base;
    $acc = 0;
    foreach ($map as $k => $v) {
        $acc += $v + $v;
    }
    return $acc;
}
echo arrayWorkStr(50), '|', arrayWorkInt(10), '|', utf8Len(7), "\n";
echo numericStrKeys(10), "\n";
$big = 1 << 52;
echo arrayOverflow($big), '|', gettype(arrayOverflow($big)), "\n";

// 2. LocalObj + fnum pure-int methods (promoted, regular ctor, void method, overflow bail, subclass!)
class FastCounter {
    public function __construct(public int $val = 0) {}
    public function inc(int $by): int {
        $this->val += $by;
        return $this->val;
    }
    public function addVoid(int $by): void {
        $this->val += $by;
    }
}
class SubFastCounter extends FastCounter {
    public function inc(int $by): int {
        $this->val += $by * 10;
        return $this->val;
    }
}
class Point2D {
    public int $x = 0;
    public int $y = 0;
    public function __construct(int $x, int $y = 5) {
        $this->x = $x;
        $this->y = $y;
    }
    public function shift(int $dx, int $dy): int {
        $this->x += $dx;
        $this->y += $dy;
        return $this->x + $this->y;
    }
}
function runCounter(int $n): int {
    $c = new FastCounter(0);
    for ($i = 0; $i < $n; $i++) {
        $c->inc($i);
    }
    $c->addVoid(5);
    return $c->val;
}
function runCounterBig(int $start, int $step): int {
    $c = new FastCounter($start);
    $c->inc($step);
    return $c->val;
}
function runSubCounter(int $n): int {
    $c = new SubFastCounter(1);
    for ($i = 0; $i < $n; $i++) {
        $c->inc($i);
    }
    return $c->val;
}
function runPoint(int $n): int {
    $p = new Point2D(2);
    $s = 0;
    for ($i = 0; $i < $n; $i++) {
        $s += $p->shift(1, 2);
    }
    return $s + $p->x * 100 + $p->y;
}
echo runCounter(100), '|', runCounterBig($big, $big), '|', runSubCounter(5), '|', runPoint(10), "\n";

// 3. Lazy builtin classes materialize cleanly on demand (Reflection, SPL, DateTime, Exceptions, Intl)
$rc = new ReflectionClass(FastCounter::class);
$it = new ArrayIterator(['x' => 1, 'y' => 2]);
$pairs = [];
foreach ($it as $k => $v) $pairs[] = "$k=$v";
$dt = new DateTimeImmutable('2026-01-02 03:04:05');
$di = new DateInterval('P2D');
$tz = new DateTimeZone('UTC');
$caught = 'none';
try {
    throw new BadMethodCallException('boom');
} catch (LogicException $e) {
    $caught = get_class($e) . ':' . $e->getMessage();
}
$loc = Locale::canonicalize('en-US');
$fmt = MessageFormatter::formatMessage('en_US', 'hi {name}', ['name' => 'zipp']);
$declared = get_declared_classes();
$hasRef = in_array('ReflectionClass', $declared, true) ? '1' : '0';
$hasSpl = in_array('RecursiveIteratorIterator', $declared, true) ? '1' : '0';
echo $rc->getShortName(), '|', implode(',', $pairs), '|', $dt->format('Y-m-d'), '|', $di->d, '|', $tz->getName(), '|', $caught, '|', $loc, '|', $fmt, '|', $hasRef, $hasSpl, "\n";
"#,
        "3915|141|6\ninteger:0=10,string:01=11,integer:-5=12\n9007199254740992|integer\n4955|9007199254740992|101|1460\nFastCounter|x=1,y=2|2026-01-02|2|UTC|BadMethodCallException:boom|en_US|hi zipp|11\n",
    );
}

#[test]
fn semantics_coalesce_globals_and_datetime_v_parity() {
    check_case_min_php(
        "coalesce_globals_datetime_v",
        r#"<?php
// 1. Null-coalescing (`fn() ?? fallback` and `??=`) evaluates left-hand side ONCE
$calls = 0;
function getVal(?string $ret): ?string {
    global $calls;
    $calls++;
    return $ret;
}
$r1 = getVal('ok') ?? 'fallback';
$c1 = $calls;
$r2 = getVal(null) ?? 'fallback';
$c2 = $calls;
$r3 = getVal('') ?? 'fallback';
$c3 = $calls;
$r4 = getVal('0') ?? 'fallback';
$c4 = $calls;

$kCalls = 0;
function nextKey(): string {
    global $kCalls;
    $kCalls++;
    return 'hit';
}
$arr = ['hit' => 'found'];
$r5 = $arr[nextKey()] ?? 'miss';
$kc1 = $kCalls;
$arr2 = [];
$r6 = $arr2[nextKey()] ??= 'assigned';
$kc2 = $kCalls;
$r7 = $arr2[nextKey()] ??= 'ignored';
$kc3 = $kCalls;
echo "$r1:$c1|$r2:$c2|$r3:$c3|$r4:$c4|$r5:$kc1|$r6:$kc2|$r7:$kc3\n";

// 2. `$GLOBALS['key'] = $val` persists across functions, nested writes, isset, unset, global alias
$topVar = 'init';
function mutateGlobals(): void {
    $GLOBALS['topVar'] = 'updated';
    $GLOBALS['createdInFn'] = 42;
    $GLOBALS['nested']['a'] = 'one';
    $GLOBALS['nested'][] = 'two';
    $GLOBALS['counter'] = 10;
    $GLOBALS['counter']++;
    $GLOBALS['counter'] += 5;
    $GLOBALS['toDelete'] = 'bye';
    unset($GLOBALS['toDelete']);
}
mutateGlobals();
function readViaGlobal(): string {
    global $topVar, $createdInFn;
    $topVar = 'via_global';
    return $createdInFn . ':' . ($GLOBALS['topVar'] ?? 'none');
}
$gRes = readViaGlobal();
echo $topVar, '|', $createdInFn, '|', $GLOBALS['nested']['a'], ',', $GLOBALS['nested'][0], '|',
    $GLOBALS['counter'], '|', (isset($GLOBALS['toDelete']) ? '1' : '0'), '|', $gRes, "\n";

// 3. `DateTimeImmutable::format('v')` & `'u'`, `createFromFormat`, `getLastErrors`, `DateTimeZone::listIdentifiers`
$d1 = new DateTimeImmutable('2025-06-15 14:30:45.789', new DateTimeZone('UTC'));
$d2 = new DateTimeImmutable('2025-06-15 14:30:45', new DateTimeZone('UTC'));
$d3 = DateTimeImmutable::createFromFormat('Y-m-d H:i:s.v', '2025-06-15 14:30:45.042', new DateTimeZone('UTC'));
$eClean = DateTimeImmutable::getLastErrors();
$bad = DateTimeImmutable::createFromFormat('Y-m-d', 'not-a-date');
$eBad = DateTimeImmutable::getLastErrors();
$roll = DateTimeImmutable::createFromFormat('!Y-m-d', '2025-02-30', new DateTimeZone('UTC'));
$eRoll = DateTimeImmutable::getLastErrors();
$tzUtc = DateTimeZone::listIdentifiers(DateTimeZone::UTC);
$tzAu = DateTimeZone::listIdentifiers(DateTimeZone::AUSTRALIA);
$tzAll = DateTimeZone::listIdentifiers();
echo $d1->format('Y-m-d H:i:s.v u'), '|', $d2->format('v'), '|', $d3->format('Y-m-d H:i:s.v'), "\n";
echo ($eClean === false ? 'clean' : 'dirty'), '|', ($bad === false ? 'false' : 'obj'), '|',
    (is_array($eBad) && $eBad['error_count'] > 0 ? 'err' : 'noerr'), '|',
    $roll->format('Y-m-d'), '|',
    (is_array($eRoll) && $eRoll['warning_count'] > 0 ? 'warn' : 'nowarn'), "\n";
echo implode(',', $tzUtc), '|', (in_array('Australia/Sydney', $tzAu, true) ? '1' : '0'), '|',
    (count($tzAll) > 50 ? '1' : '0'), "\n";
"#,
        "ok:1|fallback:2|:3|0:4|found:1|assigned:2|assigned:3\nvia_global|42|one,two|16|0|42:via_global\n2025-06-15 14:30:45.789 789000|000|2025-06-15 14:30:45.042\nclean|false|err|2025-03-02|warn\nUTC|1|1\n",
        80200,
    );
}

#[test]
fn stdlib_new_builtins_unpack_and_math_parity() {
    check_case_min_php(
        "new_builtins_and_unpack",
        r#"<?php
// Math & float checks
echo (is_finite(1.5) ? '1' : '0'), (is_finite(INF) ? '1' : '0'), (is_finite(NAN) ? '1' : '0'), '|',
    (is_infinite(INF) ? '1' : '0'), (is_nan(NAN) ? '1' : '0'), '|',
    round(deg2rad(180), 6), '|', round(rad2deg(M_PI), 6), "\n";

// checkdate
echo (checkdate(2, 29, 2024) ? '1' : '0'),
    (checkdate(2, 29, 2023) ? '1' : '0'),
    (checkdate(2, 29, 2000) ? '1' : '0'),
    (checkdate(2, 29, 1900) ? '1' : '0'),
    (checkdate(12, 31, 2025) ? '1' : '0'),
    (checkdate(13, 1, 2025) ? '1' : '0'),
    (checkdate(0, 1, 2025) ? '1' : '0'), "\n";

// strtok (2-arg init + 1-arg continuation + delimiter switch)
$tok = strtok("  alpha/beta:gamma//delta ", " /");
$toks = [];
while ($tok !== false) {
    $toks[] = $tok;
    $tok = strtok("/:");
}
echo implode(',', $toks), "\n";

// fpassthru
$fp = fopen('php://memory', 'r+');
fwrite($fp, 'hello-stream-world');
fseek($fp, 6);
ob_start();
$written = fpassthru($fp);
$captured = ob_get_clean();
fclose($fp);
echo $captured, '|', $written, "\n";

// ini_parse_quantity (PHP 8.2+)
echo ini_parse_quantity('128M'), ',',
    ini_parse_quantity('2G'), ',',
    ini_parse_quantity('512K'), ',',
    ini_parse_quantity('1024'), ',',
    ini_parse_quantity('-1'), ',',
    ini_parse_quantity('0x10K'), ',',
    ini_parse_quantity('010'), ',',
    ini_parse_quantity('0b1010'), ',',
    ini_parse_quantity(' 64m '), "\n";

// unpack & pack (EXIF TIFF binary parsing + named fields + offset + IEEE floats)
$bin = pack('a4nVvCc', "Exif", 0x0112, 0x00000001, 6, 200, -5);
$u = unpack('a4hdr/ntag/Vcnt/vorient/Cu8/ci8', $bin);
echo $u['hdr'], '|', $u['tag'], '|', $u['cnt'], '|', $u['orient'], '|', $u['u8'], '|', $u['i8'], "\n";

$uOff = unpack('vorient', $bin, 10);
echo $uOff['orient'], "\n";

$uList = unpack('C*', "\x01\x02\x03");
echo implode(',', array_keys($uList)), '=', implode(',', array_values($uList)), "\n";

$uNamedStar = unpack('C*b', "\x0a\x0b");
echo implode(',', array_keys($uNamedStar)), '=', implode(',', array_values($uNamedStar)), "\n";

$uStr = unpack('Z6z/A6a/H4hex', "hi\0xxxabc   \xde\xad");
echo $uStr['z'], '|', $uStr['a'], '|', $uStr['hex'], "\n";

$fltBin = pack('gG', 1.5, -2.25);
$flt = unpack('gf1/Gf2', $fltBin);
echo $flt['f1'], '|', $flt['f2'], "\n";
"#,
        "100|11|3.141593|180\n1010100\nalpha,beta,gamma,delta \nstream-world|12\n134217728,2147483648,524288,1024,-1,16384,8,10,67108864\nExif|274|1|6|200|-5\n6\n1,2,3=1,2,3\nb1,b2=10,11\nhi|abc|dead\n1.5|-2.25\n",
        80200,
    );
}

#[test]
fn openssl_encrypt_decrypt_all_modes_parity() {
    // Byte-for-byte parity with OpenSSL / PHP 8.4 (NIST vectors + CBC/GCM/CTR/ECB + tamper rejection)
    let src = r#"<?php
$key32 = str_repeat("\x11", 32);
$key16 = str_repeat("\x22", 16);
$iv16  = str_repeat("\x33", 16);
$iv12  = str_repeat("\x44", 12);
$msg   = "Hello ZIPP OpenSSL AES-256-GCM & CBC secret payload!";

// 1. AES-256-CBC (base64 default + OPENSSL_RAW_DATA + OPENSSL_ZERO_PADDING)
$ctCbc = openssl_encrypt($msg, 'aes-256-cbc', $key32, 0, $iv16);
$ptCbc = openssl_decrypt($ctCbc, 'aes-256-cbc', $key32, 0, $iv16);
$ctRaw = openssl_encrypt($msg, 'aes-256-cbc', $key32, OPENSSL_RAW_DATA, $iv16);
$ptRaw = openssl_decrypt($ctRaw, 'aes-256-cbc', $key32, OPENSSL_RAW_DATA, $iv16);
$ctZp  = openssl_encrypt("0123456789abcdef", 'aes-128-cbc', $key16, OPENSSL_RAW_DATA | OPENSSL_ZERO_PADDING, $iv16);
$ptZp  = openssl_decrypt($ctZp, 'aes-128-cbc', $key16, OPENSSL_RAW_DATA | OPENSSL_ZERO_PADDING, $iv16);

// 2. AES-256-GCM with AAD + by-ref &$tag + tamper rejection
$tag = '';
$ctGcm = openssl_encrypt($msg, 'aes-256-gcm', $key32, OPENSSL_RAW_DATA, $iv12, $tag, 'header-aad');
$ptGcm = openssl_decrypt($ctGcm, 'aes-256-gcm', $key32, OPENSSL_RAW_DATA, $iv12, $tag, 'header-aad');
$badTag = $tag;
$badTag[0] = chr(ord($badTag[0]) ^ 0xFF);
$rejTag = openssl_decrypt($ctGcm, 'aes-256-gcm', $key32, OPENSSL_RAW_DATA, $iv12, $badTag, 'header-aad');
$rejAad = openssl_decrypt($ctGcm, 'aes-256-gcm', $key32, OPENSSL_RAW_DATA, $iv12, $tag, 'wrong-aad');

// 3. AES-128-CTR & AES-128-ECB (NIST FIPS-197 Appendix B test vector: key=0001..0f, pt=0011..ff -> ct=69c4e0d86a7b0430d8cdb78070b4c55a)
$ctCtr = openssl_encrypt($msg, 'aes-128-ctr', $key16, OPENSSL_RAW_DATA, $iv16);
$ptCtr = openssl_decrypt($ctCtr, 'aes-128-ctr', $key16, OPENSSL_RAW_DATA, $iv16);
$nistKey = hex2bin('000102030405060708090a0b0c0d0e0f');
$nistPt  = hex2bin('00112233445566778899aabbccddeeff');
$nistCt  = bin2hex(openssl_encrypt($nistPt, 'aes-128-ecb', $nistKey, OPENSSL_RAW_DATA | OPENSSL_ZERO_PADDING));

echo ($ptCbc === $msg ? '1' : '0'), ($ptRaw === $msg ? '1' : '0'), ($ptZp === '0123456789abcdef' ? '1' : '0'), '|',
    strlen($tag), '|', ($ptGcm === $msg ? '1' : '0'), ($rejTag === false ? '1' : '0'), ($rejAad === false ? '1' : '0'), '|',
    ($ptCtr === $msg ? '1' : '0'), '|', $nistCt, '|',
    openssl_cipher_iv_length('aes-256-cbc'), ',', openssl_cipher_iv_length('aes-256-gcm'), ',', openssl_cipher_iv_length('aes-128-ecb'), "\n";
"#;
    let expected = "111|16|111|1|69c4e0d86a7b0430d8cdb78070b4c55a|16,12,0\n";
    let got = run_zipp_php(src);
    assert_eq!(got, expected);
    // Also verify against real PHP CLI when openssl extension is loaded
    if let Some(has_ssl) = run_system_php("<?php echo extension_loaded('openssl') ? '1' : '0';") {
        if has_ssl == "1" {
            let sys = run_system_php(src).unwrap();
            assert_eq!(got, sys, "ZIPP OpenSSL diverged from PHP 8.4 OpenSSL");
        }
    }
}

#[test]
fn fast_int_bitwise_mod_and_inline_array_parity() {
    check_case(
        "fast_int_bitwise_mod_inline_arr",
        r#"<?php
function bitLoop(int $n): int {
    $s = 0;
    for ($i = 0; $i < $n; $i++) {
        $s += (($i & 15) | (($i >> 1) ^ 3)) + ($i % 7);
    }
    return $s;
}
function shiftCheck(int $x, int $s): int {
    return ($x << $s) + (~$x);
}
function modCheck(int $a, int $b): int {
    return $a % $b;
}
// Fast path (in i32) AND exact 64-bit bailout (> i32 overflow on << 40 and 64-bit operands)
echo bitLoop(100), '|', shiftCheck(5, 3), '|', shiftCheck(1, 40), '|', shiftCheck(-10, 2), '|', modCheck(-17, 5), "\n";

// Batched array literals + inlined static-key PhpArray get/isset/coalesce + refs fallback + direct json_encode
$refVal = 'live';
$withRef = ['a' => &$refVal, 'n' => null];
$plain = ['id' => 7, 'nullk' => null, 'str' => 'a/b "c"'];
$list = ['x', 'y', 'z'];
$strTarget = "hi";
echo ($plain['id'] ?? 0), '|', ($plain['nullk'] ?? 9), '|', ($plain['miss'] ?? 8), '|',
    (isset($plain['id']) ? '1' : '0'), (isset($plain['nullk']) ? '1' : '0'), (isset($plain['miss']) ? '1' : '0'), '|',
    ($withRef['a'] ?? 'x'), '|', ($withRef['n'] ?? 'y'), '|', $list[1], '|', ($strTarget[1] ?? 'z'), '|',
    json_encode($plain), '|', json_encode($list), "\n";
"#,
        "3114|34|1099511627774|-31|-2\n7|9|8|100|live|y|y|i|{\"id\":7,\"nullk\":null,\"str\":\"a\\/b \\\"c\\\"\"}|[\"x\",\"y\",\"z\"]\n",
    );
}

#[test]
fn fast_int_local_map_coalesce_cow_hoist_and_const_fold_parity() {
    check_case(
        "fast_int_local_map_coalesce_cow_hoist",
        r#"<?php
function mixedLocalMap(int $n): int {
    $row = ['id' => 42, 'name' => 'alice', 'bio' => null, 'flag' => true, 'zero' => 0];
    $acc = 0;
    for ($i = 0; $i < $n; $i++) {
        $a = $row['id'] ?? 0;
        $b = $row['missing'] ?? 7;
        $c = $row['bio'] ?? 3;
        $d = isset($row['name']) ? 1 : 0;
        $e = isset($row['bio']) ? 10 : 2;
        $f = $row['zero'] ?? 99;
        $acc += $a + $b + $c + $d + $e + $f;
    }
    return $acc;
}

function cowHoistLoop(): string {
    $out = [];
    for ($i = 0; $i < 3; $i++) {
        $a = ['x', 'y'];
        $a[] = (string)$i;
        $nested = ['tags' => ['p', 'q']];
        $nested['tags'][] = 'r' . $i;
        $out[] = implode(',', $a) . ':' . implode(',', $nested['tags']);
    }
    return implode('|', $out);
}

echo mixedLocalMap(10), "\n";
echo cowHoistLoop(), "\n";
echo OPENSSL_RAW_DATA, ',', JSON_UNESCAPED_SLASHES | JSON_UNESCAPED_UNICODE, ',', PHP_INT_SIZE, ',', IMG_FLIP_BOTH, "\n";
"#,
        "550\nx,y,0:p,q,r0|x,y,1:p,q,r1|x,y,2:p,q,r2\n1,320,8,3\n",
    );

    // Namespace shadowing MUST NOT be broken by global builtin constant folding!
    check_case(
        "const_fold_namespace_shadow",
        r#"<?php
namespace CustomNs;
const OPENSSL_RAW_DATA = 99;
const JSON_UNESCAPED_SLASHES = 777;
echo OPENSSL_RAW_DATA, '|', \OPENSSL_RAW_DATA, '|', JSON_UNESCAPED_SLASHES, '|', \JSON_UNESCAPED_SLASHES, "\n";
"#,
        "99|1|777|64\n",
    );
}

#[test]
fn prefixed_map_keys_preserve_text_and_order() {
    check_case(
        "integer suffixes, key snapshots and mixed prefixes",
        r#"<?php
function summarize(int $n): int {
    $hits = [];
    $stats = 0;
    for ($i = -5; $i < $n; ++$i) {
        $key = 'zone/' . ($i % 6);
        $hits[$key] = ($hits[$key] ?? 0) + 1;
        $stats += isset($hits['zone/' . ($i % 6)]) ? strlen($key) : 99;
    }
    $v = 0;
    foreach ($hits as $key => $cnt) {
        $v = $v * 10 + strlen($key);
        $stats += $cnt * (int)substr($key, 5);
    }
    return $v + $stats + $hits['zone/' . -3];
}
function changed(int $n): int {
    $a = ['col' . $n => 3];
    $a['col' . $n] = ++$n;
    return ($a['col' . ($n - 1)] ?? 0) * 10 + ($a['col' . $n] ?? 0);
}
function separate(int $n): int {
    $a = [];
    for ($i = 0; $i < $n; ++$i) {
        $key = 'p' . $i;
        $a[$key] = 4;
        $a['q' . $i] = 6;
        $a['p0'] = 2;
    }
    return $a['p0'] + $a['q0'] * 10 + count($a);
}
echo summarize(1200), ' ', changed(8), ' ', separate(1000), "\n";
"#,
        "77777676887 90 2062\n",
    );
}

#[test]
fn fast_int_bounded_suffixes_and_trim_thresholds() {
    check_case(
        "signed suffixes, nested loop caches and length comparisons",
        r#"<?php
function suffixes(int $n): int {
    $dict = [];
    $steps = 0;
    for ($i=-22; $i < $n; ++$i) {
        $key = 'A' . ($i % 9);
        $other = 'B' . ($i % 9);
        $dict[$key] = ($dict[$key] ?? 0) + 1;
        $dict[$other] = ($dict[$other] ?? 0) + 2;
        for ($j = 0; $j < 3; ++$j) {
            $sub = 'idx:' . ($j % 2);
            $steps += strlen($sub);
        }
        $mixed = 'A' . (++$steps % 5);
        $dict[$mixed] = ($dict[$mixed] ?? 0) + 3;
    }
    $s = 0;
    foreach ($dict as $word => $count) {
        $s += $count * ((int) substr($word, 1) + 9);
    }
    return $s + count($dict) + $steps;
}
function compareLengths(int $n): int {
    $score = 0;
    for ($i=0; $i<$n; $i++) {
        foreach (explode('|', strtolower("|AAAa|AAaAaaa|AAabcdAA|aBC|abcd|abcdef|xy|xabcd|")) as $word) {
            if (strlen(trim($word,"a")) >= 4) ++$score;
            if (strlen(trim($word,"a")) > 4) $score += 2;
            if (strlen(trim($word,"a")) < 4) $score += 4;
            if (strlen(trim($word,"a")) <= 4) $score += 8;
        }
    }
    return $score;
}
echo suffixes(260), " ", compareLengths(50), "\n";
"#,
        "24325 5100\n",
    );
}

#[test]
fn ascii_explode_iteration_snapshots_and_case() {
    check_case(
        "ASCII foreach fields, delimiters, casing, control flow and mutation",
        r#"<?php
function fields(int $n): int {
    $value = 0;
    for ($i = 0; $i < $n; ++$i) {
        $source = "|a::||:BCD:|";
        foreach (explode("|", strtolower($source)) as $s) {
            $source = ".";
            $value = $value * 10 + strlen(trim($s, ":")) + 1;
            if (strlen($s) === 0) continue;
            $value += strlen($s);
        }
    }
    return $value;
}
function readCase(int $n): int {
    $result = 0;
    foreach (explode("|", strtolower("Aa|Bb|")) as $s) {
        $result = $result * 10 + strlen(trim($s, "a")) + 1;
    }
    foreach (explode("|", strtoupper("Aa|Bb|")) as $t) {
        $raw = "$t:$t";
        $result = $result * 10 + strlen(trim($raw, "B"));
    }
    foreach (explode("X", strtoupper("AxBxC")) as $v) {
        $result = $result * 10 + strlen($v);
    }
    return $result;
}
function fieldsControl(int $n): int {
    $v = 0;
    foreach (explode(";", "") as $s) $v++;
    foreach (explode(";", "ab;c;def;gh") as $t) {
        foreach (explode(":", "A:BB") as $u) {
            if (strlen($t) === 1) continue 2;
            if (strlen($t) >= 3) break 2;
            $v += strlen($u) + strlen($t);
        }
    }
    return $v;
}
function writableFields(int $n): int {
    $v = 0;
    $s = "initial";
    foreach (explode(";", "ab;c;def") as $s) {
        $s = $s . "-";
        $v += strlen($s);
    }
    return $v + strlen($s);
}
echo fields(2), ' ', readCase(2), ' ', fieldsControl(2), ' ', writableFields(2), "\n";
"#,
        "1519115191 131511111 8 13\n",
    );
}

#[test]
fn ascii_split_trim_and_first_map_write() {
    check_case(
        "ASCII foreach, map coalescing, exact casts and fallback cases",
        r#"<?php
function sumParts(int $n): int {
    $v = 0;
    for ($i = 0; $i < $n; ++$i) {
        $text = " ::|.Ab...|:$i:|..|";
        foreach (explode('|', strtolower($text)) as $part) {
            $len = strlen(trim($part, ".:"));
            if ($len === 0) continue;
            $v += $len;
            if ($v > 100) break;
        }
    }
    return $v;
}
function checkMasks(int $n): int {
    $x = " \tHi$n \n";
    $fixed = "abcd";
    $empty = strlen(trim($fixed, $fixed = "abc"));
    return $empty + strlen(trim($x)) + strlen(trim($x, "")) + strlen(trim("zzzAzz", "a..z"));
}
function aggregate(int $n): int {
    $counts = [];
    for ($i=0; $i<$n; $i++) {
        $key = "tag-" . ($i % 11);
        $counts[$key] = ($counts[$key] ?? 0) + 2;
    }
    $v = 0;
    foreach ($counts as $key => $count) {
        $value = (int) substr($key, 4);
        $v += $count * ($value + 1);
    }
    return $v;
}
function toIntExact(int $n): int {
    return (int) substr("x9007199254740993tail", $n);
}
function castSnapshot(int $n): int {
    return (int) $n * ++$n;
}
function substrExact(int $n): int {
    return strlen(substr("ABC", $n));
}
echo sumParts(50), " ", checkMasks(-3), " ", aggregate(57), " ", toIntExact(1), "\n";
echo castSnapshot(2), ' ', substrExact(-2), " ", substrExact(10), " ", substrExact(-200), "\n";
$arr = ['x' => 5];
$alias = &$arr['x'];
$arr['x'] = ($arr['x'] ?? 0) + 3;
echo $alias, ' ', (-45 % 7), ' ', (12.0 % 5), ' ', (PHP_INT_MIN % -1), "\n";
foreach (explode("::", "abc::ÄÖß::::HELLO::") as $chunk) {
    echo strlen(strtolower($chunk)), '/', strlen(strtoupper($chunk)), ',';
}
echo "\n";
foreach (explode(";", str_repeat('x', 65538).';x') as $chunk) {
    echo strlen(trim($chunk,'x')), ',';
}
echo "\n";
echo implode(",",explode(".", "x.y.z", 0)), ' ', implode(",",explode(".", "x.y.z",-1)), "\n";
try { foreach (explode('', 'test') as $s) echo 'bad'; }
catch (ValueError $e) { echo "empty separator\n"; }
"#,
        "128 13 666 9007199254740993\n6 2 0 3\n8 -3 2 0\n3/3,6/6,0/0,5/5,0/0,\n0,0,\nx.y.z x,y\nempty separator\n",
    );
}

#[test]
fn php_truthiness_for_ascii_results() {
    check_case(
        "the strings zero and empty are false",
        r#"<?php
function testLoop(int $n): int {
    $i = 0;
    do {
        if (++$i > $n) break;
    } while (trim(' 0 '));
    return $i;
}
function negated(int $n): int { return !trim('   ') ? $n : 0; }
function negatedZero(int $n): int { return !trim(' 0 ') ? $n : 0; }
echo testLoop(3), ' ', negated(2), ' ', negatedZero(4), "\n";
"#,
        "1 2 4\n",
    );
}

#[test]
fn snapshot_ascii_values_before_argument_writes() {
    check_case(
        "argument writes do not change previously evaluated expressions",
        r#"<?php
function trimAssignment(int $n): int { return strlen(trim($x='xyz', $x='y')); }
function sliceAssignment(int $n): int { return strlen(substr($x='xyz',strlen($x='y'))); }
function sliceInterp(int $n): int { $x='abc'; return strlen(substr("$x",strlen($x='y'))); }
function trimInterp(int $n): int { $x='abc'; return strlen(trim("$x",$x='y')); }
function trimConcat(int $n): int { return strlen(trim(($x='abc').($x='y'))); }
echo trimAssignment(1), ' ', sliceAssignment(1), ' ', sliceInterp(1), ' ',
    trimInterp(1), ' ', trimConcat(1), "\n";
"#,
        "3 2 2 3 4\n",
    );
}

#[test]
fn snapshot_recursive_operands_and_map_keys() {
    check_case(
        "assignment and preincrement results survive later writes",
        r#"<?php
function incRec(int $x): int { return $x>0 ? incRec($x-1) : ++$x + ++$x; }
function setRec(int $x): int { return $x>0 ? setRec($x-1) : ($x=2) + ($x=3); }
function passRec(int $x, int $n): int { return $n>0 ? passRec($x, $x=0) : $x; }
function firstKey(int $n): int {
    $m = [];
    $m[$k='abc'] = strlen(trim($k='y'));
    return $m['abc'] ?? 0;
}
function literalKey(int $n): int {
    $k = 0;
    $m = [++$k => strlen(trim('xy')) + ($k=3)];
    return $m[1] ?? 0;
}
function lookupKey(int $n): int {
    $m = [];
    $k = 0;
    $m[$k=1] = ($m[$k] ?? 0) + ($k=3);
    return $m[1] ?? 0;
}
function replaceArray(int $n): int {
    $m = [];
    $m['x'] = ($m['x'] ?? 0) + 1;
    $m = ['x' => ($m['x'] ?? 0) + 1];
    return $m['x'];
}
function nestedWrite(int $n): int {
    $m = [];
    $m[$m['x']=1] = ($m[1] ?? 0) + 1;
    $sum = 0;
    foreach ($m as $k => $v) {
        if ($k >= 0) $sum += 1;
    }
    return $sum;
}
echo incRec(1), ' ', setRec(1), ' ', firstKey(1), ' ', literalKey(1), ' ', lookupKey(1), ' ',
    replaceArray(1), ' ', nestedWrite(1), ' ', passRec(1,1), "\n";
"#,
        "3 5 1 5 3 2 2 1\n",
    );
}

#[test]
fn short_circuit_branches_do_not_define_unexecuted_locals() {
    check_case(
        "skipped branches cannot establish a local variable",
        r#"<?php
function ternaryLocal(int $j): int {
    $k = $j ? trim("abc") : ($x = "a");
    return isset($x) ? 1 : 0;
}
function defaultLocal(int $j): int {
    $m = [];
    $m["k"] = ($m["k"] ?? 1);
    $k = $m["k"] ?? ($i=5);
    return isset($i) ? 1 : 0;
}
function issetLocal(int $j): int {
    $m = [];
    $m["k"] = ($m["k"] ?? 1);
    $k = isset($m["x"], $m[$i="z"]);
    return isset($i) ? 1 : 0;
}
echo ternaryLocal(1), ' ', ternaryLocal(0), ' ', defaultLocal(1), ' ', issetLocal(1), "\n";
"#,
        "0 1 0 0\n",
    );
}

#[test]
fn namespaced_string_functions_override_builtins() {
    check_case(
        "namespaced functions take precedence over builtin fast paths",
        r#"<?php
namespace Shadow;
function trim($s, $mask) { return "s"; }
function explode($s,$text) { return ["AB", "C"]; }
function strlen($s) { return 70; }
function test(int $n): int {
    $a = 0;
    foreach (explode(",", "hi,there,x") as $s) {
        $a += strlen(trim($s, 'xy')) + \strlen($s);
    }
    return $a + $n;
}
echo test(3), "\n";
"#,
        "146\n",
    );
}

#[test]
fn foreach_kv_cache_and_cursor_isolation_parity() {
    check_case(
        "foreach_kv_cursor_isolation",
        r#"<?php
$a = ['first' => 10, 'second' => 20, 'third' => 30];
reset($a);
$c0 = key($a) . '=' . current($a);
next($a);
$c1 = key($a) . '=' . current($a);

// Warm foreach multiple times (hits `_kv` snapshot cache) without disturbing `_e` cursor!
$s1 = 0;
foreach ($a as $k => $v) { $s1 += $v; }
$s2 = 0;
foreach ($a as $k => $v) { $s2 += $v; }
$c2 = key($a) . '=' . current($a);
next($a);
$c3 = key($a) . '=' . current($a);

// Mutate array: MUST invalidate `_kv` snapshot cache!
$a['fourth'] = 40;
unset($a['second']);
$keys = [];
$vals = [];
foreach ($a as $k => $v) { $keys[] = $k; $vals[] = $v; }

// By-ref foreach mutation: MUST invalidate `_kv` snapshot cache!
foreach ($a as &$rv) { $rv += 1; }
unset($rv);
$afterRef = [];
foreach ($a as $k => $v) { $afterRef[] = "$k:$v"; }

echo "$c0|$c1|$s1|$s2|$c2|$c3\n";
echo implode(',', $keys), '|', implode(',', $vals), "\n";
echo implode(',', $afterRef), "\n";
"#,
        "first=10|second=20|60|60|second=20|third=30\nfirst,third,fourth|10,30,40\nfirst:11,third:31,fourth:41\n",
    );
}

#[test]
fn native_fast_paths_edge_cases_parity() {
    check_case(
        "native_fast_paths_edge_cases",
        r#"<?php
// 1. str_replace: short stack, >256B spill, >8 pairs, count ref, shorter replace array, unmodified
$cnt = 0;
$r1 = str_replace(['a', 'b', 'c'], ['X', 'Y'], 'abcabc', $cnt);
$longSubj = str_repeat('hello {k} ', 35); // > 256B heap path (350B -> 875B)
$r2 = str_replace('{k}', 'WORLD_LONGER_TOKEN', $longSubj, $cnt2);
$spillSubj = str_repeat('x{k}', 25); // 100B <= 256B stack path that spills > 256B on replace!
$r2b = str_replace('{k}', '0123456789ABCDEF', $spillSubj, $cnt2b); // 25 * 17 = 425B
$keys10 = ['k0','k1','k2','k3','k4','k5','k6','k7','k8','k9'];
$vals10 = ['0','1','2','3','4','5','6','7','8','9'];
$r3 = str_replace($keys10, $vals10, 'k0-k5-k9');
$r4 = str_replace('zzz', 'yyy', 'untouched', $cnt4);
echo "$r1:$cnt|", strlen($r2), ":$cnt2|", strlen($r2b), ":$cnt2b|$r3|$r4:$cnt4\n";

// 2. json_encode / json_decode: empty/1-byte strings, numeric & duplicate keys, escapes, Unicode, flags
$obj = json_decode('{"":"empty","a":"b","0":"zero","42":100,"-7":200,"01":"lead","dup":1,"dup":2,"u":"caf\u00e9 \ud83d\ude00"}', true);
echo $obj[''], '|', $obj['a'], '|', $obj[0], '|', $obj[42], '|', $obj[-7], '|', $obj['01'], '|', $obj['dup'], '|', strlen($obj['u']), '|', json_last_error(), "\n";
echo json_encode(['a' => 'x/y', 'u' => "caf\xc3\xa9", 'e' => []]), "\n";
echo json_encode(['a' => 'x/y', 'u' => "caf\xc3\xa9", 'e' => []], JSON_UNESCAPED_SLASHES | JSON_UNESCAPED_UNICODE | JSON_FORCE_OBJECT), "\n";

// 3. preg_match: anchored prefix hit/miss, optional & named captures, offset, UTF-8 /u
$m1 = []; $h1 = preg_match('#^/api/v1/items/(\d+)(?:/([a-z]+))?$#', '/api/v1/items/42', $m1);
$m2 = []; $h2 = preg_match('#^/api/v1/items/(?P<id>\d+)/meta$#', '/api/v1/items/77/meta', $m2);
$m3 = []; $h3 = preg_match('#^/api/v1/other$#', '/api/v1/items/77/meta', $m3);
$m4 = []; $h4 = preg_match('/\d+/', 'abc123def456', $m4, 0, 6);
echo "$h1:", count($m1), ":{$m1[1]}|$h2:{$m2['id']}|$h3:", count($m3), "|$h4:{$m4[0]}\n";

// 4. unpack: repeated, duplicate keys, int keys, A/a/Z/h/H, x/X/@, offset, truncated -> false
$pkt = pack('a4A4Z4H4vvVV', "Exif", "ab  ", "hi\0x", "dead", 0x0112, 3, 1, 6);
$u1 = unpack('a4hdr/A4sp/Z4zt/H4hx/vtag/vtype/Vcnt/Vval', $pkt);
$u2 = unpack('C3b', "\x01\x02\x03\x04", 1);
$u3 = unpack('Cdup/Cdup', "\x0a\x14");
$u4 = @unpack('V10too_big', "\x01\x02");
echo "{$u1['hdr']}|{$u1['sp']}|{$u1['zt']}|{$u1['hx']}|{$u1['tag']}|{$u1['val']}|{$u2['b1']},{$u2['b2']},{$u2['b3']}|{$u3['dup']}|", ($u4 === false ? 'F' : 'T'), "\n";
"#,
        "XYXY:6|875:35|425:25|0-5-9|untouched:0\nempty|b|zero|100|200|lead|2|10|0\n{\"a\":\"x\\/y\",\"u\":\"caf\\u00e9\",\"e\":[]}\n{\"a\":\"x/y\",\"u\":\"caf\u{00e9}\",\"e\":{}}\n1:2:42|1:77|0:0|1:456\nExif|ab|hi|dead|274|6|2,3,4|20|F\n",
    );
}

/// A replacement is text: `$&` and `$1` in it mean nothing to `str_replace`,
/// also when an argument is not a string and the runtime's own path runs.
#[test]
fn str_replace_takes_the_replacement_literally() {
    check_case(
        "str_replace_literal_replacement",
        r#"<?php
echo str_replace('a', '$&', 'cat'), '|';
echo str_replace([1.5, 'a'], '$&', 'a1.5b'), '|';
echo str_replace([1.5, 'a'], ['$$', "$'"], 'a1.5b'), '|';
echo str_replace(1.5, '$`x', 'a1.5b1.5', $n), $n, '|';
echo implode(',', str_replace(['a', 'b'], '$1$', ['x' => 'abba', 'y' => 'zz', 'z' => 'b'], $m)), $m, '|';
echo str_ireplace('A', '$&', 'cat'), "\n";
"#,
        "c$&t|$&$&b|$'$$b|a$`xb$`x2|$1$$1$$1$$1$,zz,$1$5|c$&t\n",
    );
}

#[test]
fn openssl_hardware_simd_lengths_and_auth_parity() {
    let src = r#"<?php
$key16 = str_repeat('A', 16);
$key24 = str_repeat('B', 24);
$key32 = str_repeat('K', 32);
$iv12 = str_repeat('I', 12);
$iv16 = str_repeat('J', 16);

$ok = 0;
$lens = [0, 1, 15, 16, 17, 127, 128, 129, 255, 256, 4096];
foreach ($lens as $len) {
    // Mix ASCII and full 0..255 binary plaintexts to cover both is_ascii=true and is_ascii=false paths!
    $pt = '';
    for ($i = 0; $i < $len; $i++) {
        $pt .= chr(($len === 129 || $len === 256) ? (($i * 37 + 13) & 255) : (65 + ($i % 26)));
    }
    foreach ([['aes-128-gcm', $key16], ['aes-192-gcm', $key24], ['aes-256-gcm', $key32]] as [$c, $k]) {
        $tag = '';
        $ct = openssl_encrypt($pt, $c, $k, OPENSSL_RAW_DATA, $iv12, $tag, 'aad-hdr');
        $dec = openssl_decrypt($ct, $c, $k, OPENSSL_RAW_DATA, $iv12, $tag, 'aad-hdr');
        if ($dec === $pt && strlen($tag) === 16) $ok++;
    }
    foreach ([['aes-128-cbc', $key16], ['aes-256-cbc', $key32], ['aes-256-ctr', $key32], ['aes-256-ecb', $key32]] as [$c, $k]) {
        $iv = ($c === 'aes-256-ecb') ? '' : $iv16;
        $ct = openssl_encrypt($pt, $c, $k, OPENSSL_RAW_DATA, $iv);
        $dec = openssl_decrypt($ct, $c, $k, OPENSSL_RAW_DATA, $iv);
        if ($dec === $pt) $ok++;
    }
}
// Base64 mode + GCM tamper / wrong AAD rejection + CBC bad padding rejection
$tag = '';
$b64 = openssl_encrypt('hello world 4096', 'aes-256-gcm', $key32, 0, $iv12, $tag, 'aad');
$b64ok = openssl_decrypt($b64, 'aes-256-gcm', $key32, 0, $iv12, $tag, 'aad') === 'hello world 4096';
$badTag = $tag; $badTag[0] = chr(ord($badTag[0]) ^ 1);
$rejTag = openssl_decrypt($b64, 'aes-256-gcm', $key32, 0, $iv12, $badTag, 'aad') === false;
$rejAad = openssl_decrypt($b64, 'aes-256-gcm', $key32, 0, $iv12, $tag, 'wrong') === false;
$cbcCt = openssl_encrypt('padded', 'aes-256-cbc', $key32, OPENSSL_RAW_DATA, $iv16);
$cbcBad = $cbcCt; $cbcBad[15] = chr(ord($cbcBad[15]) ^ 0xFF);
$rejPad = openssl_decrypt($cbcBad, 'aes-256-cbc', $key32, OPENSSL_RAW_DATA, $iv16) === false;
echo $ok, '|', ($b64ok ? 1 : 0), ($rejTag ? 1 : 0), ($rejAad ? 1 : 0), ($rejPad ? 1 : 0), "\n";
"#;
    let expected = "77|1111\n";
    let got = run_zipp_php(src);
    assert_eq!(got, expected);
    if let Some(has_ssl) = run_system_php("<?php echo extension_loaded('openssl') ? '1' : '0';") {
        if has_ssl == "1" {
            let sys = run_system_php(src).unwrap();
            assert_eq!(got, sys, "ZIPP OpenSSL hardware/SIMD diverged from PHP 8.4 OpenSSL");
        }
    }
}

#[test]
#[ignore]
fn compile_external_corpus_dir() {
    let dir = std::env::var("ZIPP_PHP_CORPUS_DIR").expect("set ZIPP_PHP_CORPUS_DIR");
    fn walk(p: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        if let Ok(rd) = std::fs::read_dir(p) {
            for e in rd.flatten() {
                let ep = e.path();
                if ep.is_dir() {
                    walk(&ep, out);
                } else if ep.extension().is_some_and(|x| x == "php") {
                    out.push(ep);
                }
            }
        }
    }
    let mut files = Vec::new();
    walk(std::path::Path::new(&dir), &mut files);
    let total = files.len();
    let mut ok = 0usize;
    let mut failures: Vec<(String, String)> = Vec::new();
    for f in &files {
        let Ok(bytes) = std::fs::read(f) else { continue };
        let src: String = bytes.iter().map(|&b| b as char).collect();
        match compile_php_program(
            &src,
            PhpProgramConfig {
                file: f.display().to_string(),
                base_dir: ".".to_owned(),
                ..Default::default()
            },
        ) {
            Ok(_) => ok += 1,
            Err(e) => failures.push((f.display().to_string(), e)),
        }
    }
    println!("Compiled {ok}/{total} files ({} failures)", failures.len());
    for (f, e) in failures.iter().take(40) {
        println!("FAIL: {f}\n  {e}");
    }
    assert!(failures.is_empty(), "{} files failed to compile", failures.len());
}
