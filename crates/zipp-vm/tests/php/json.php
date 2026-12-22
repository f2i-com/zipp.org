<?php
ob_start(fn($s) => preg_replace('/#\d+ \(/', '# (', $s));
error_reporting(0);
var_dump(bin2hex(json_decode('"\u00e9"')), json_decode('"\u20ac"') === "\u{20ac}", json_decode('{"k":"caf\u00e9"}')->k, bin2hex(json_decode('"\ud83d\ude00"')));
var_dump(json_decode('9007199254740993'), json_decode('{"id":1234567890123456789}')->id, json_decode('1.0'), json_decode('[1.0, 1, 1e2, -0, -0.0, 12345678901234567890]'));
function enc($v, $f = 0, $d = 512) { $r = json_encode($v, $f, $d); var_dump($r, json_last_error(), json_last_error_msg()); }
enc(NAN); enc("a\xff"); enc("a\xff", JSON_INVALID_UTF8_SUBSTITUTE); enc("a\xffb", JSON_INVALID_UTF8_IGNORE); enc([[1]], 0, 1); enc(["a" => INF, "b" => 1], JSON_PARTIAL_OUTPUT_ON_ERROR);
enc("\u{2028}/<é>&'\"", JSON_UNESCAPED_UNICODE); enc("\u{2028}/<é>&'\"", JSON_HEX_TAG | JSON_HEX_AMP | JSON_HEX_APOS | JSON_HEX_QUOT | JSON_UNESCAPED_SLASHES);
enc([], JSON_PRETTY_PRINT); enc(["a" => [], "b" => new stdClass, "c" => [1, [2]]], JSON_PRETTY_PRINT); enc([1 => 1]); enc([1], JSON_FORCE_OBJECT); enc("12", JSON_NUMERIC_CHECK);
foreach (['{"a":1', '', '[1,]', "\"\x01\"", '"\ud800"', '{"a":{"b":1}}', 'nul', ' true ', '01', '"a'] as $t) { var_dump(json_decode($t, true, 2), json_last_error(), json_last_error_msg()); }
try { json_decode('{', false, 512, JSON_THROW_ON_ERROR); } catch (JsonException $e) { echo $e->getMessage(), $e->getCode(), "\n"; }
var_dump(json_decode('12345678901234567890', false, 512, JSON_BIGINT_AS_STRING), json_decode('{"0":1,"":2}', true), json_decode('{"0":1,"":2}'));
enc(["\xff" => 1], JSON_PARTIAL_OUTPUT_ON_ERROR);
foreach ([[], [[]], new stdClass, (object)["a" => []]] as $v) { enc($v, 0, 0); enc($v, 0, 1); enc($v, JSON_PARTIAL_OUTPUT_ON_ERROR, 0); }
