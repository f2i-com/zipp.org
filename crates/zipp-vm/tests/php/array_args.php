<?php
error_reporting(0);
// Messages for a built-in function's array argument that is not one.
foreach ([
  fn() => count(5), fn() => count(null), fn() => count("s"), fn() => count(new stdClass), fn() => sizeof(1.5), fn() => count([1, [2, 3, [4]]], COUNT_RECURSIVE), fn() => count([1, [2, 3]], 0), fn() => sizeof([1, [2]], 1), fn() => count([1], 2),
  fn() => in_array(1, 5), fn() => array_search(1, null), fn() => array_key_exists("a", 5), fn() => key_exists("a", "s"),
  fn() => array_keys(5), fn() => array_values("x"), fn() => array_merge([1], 5), fn() => array_merge(5), fn() => array_map('strlen', 5), fn() => array_map(null, [1], 5),
  fn() => array_filter(5), fn() => array_sum(5), fn() => array_product("x"), fn() => array_combine(5, []), fn() => array_combine([], 5), fn() => array_diff(5, []), fn() => array_diff([], 5),
  fn() => array_diff_key([1], 5), fn() => array_intersect([1], 5), fn() => array_intersect_key([1], 5), fn() => array_flip(5), fn() => array_reverse(5), fn() => array_slice(5, 1), fn() => array_replace([1], 5), fn() => array_replace(5),
  fn() => array_unique(5), fn() => array_column(5, 'a'), fn() => array_chunk(5, 1), fn() => array_pad(5, 1, 1), fn() => array_reduce(5, 'max'), fn() => array_is_list(5), fn() => array_key_first(5), fn() => array_fill_keys(5, 1),
  function () { $x = 5; return sort($x); }, function () { $x = 5; return array_pop($x); }, function () { $x = 5; return array_push($x, 1); }, function () { $x = 5; return array_shift($x); }, function () { $x = 5; return array_unshift($x, 1); }, function () { $x = 5; return array_splice($x, 1); },
  function () { $x = 5; return usort($x, 'strcmp'); }, function () { $x = 5; return ksort($x); }, function () { $x = 5; return array_walk($x, 'strlen'); }, function () { $x = 5; return end($x); }, function () { $x = 5; return reset($x); }, function () { $x = 5; return next($x); }, function () { $x = 5; return shuffle($x); }, fn() => current(5), fn() => key(5), fn() => extract(5),
  fn() => implode(',', 5), fn() => implode(5), fn() => implode(',', [1, 2]), fn() => array_rand(5), fn() => array_rand([]), fn() => array_count_values(5), fn() => iterator_to_array(5), fn() => max(5), fn() => max([]), fn() => min(1, 'a'), fn() => max("abc", 5),
] as $f) { try { $r = @$f(); echo json_encode($r), "\n"; } catch (Throwable $e) { echo get_class($e), ": ", $e->getMessage(), "\n"; } }
