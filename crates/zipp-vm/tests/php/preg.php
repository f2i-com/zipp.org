<?php
error_reporting(0);
function j($v) { echo json_encode($v), "\n"; }
echo preg_match('/abc$/', "abc\n"), preg_match('/^a$/', "a\n"), preg_replace('/x$/', 'y', "x\n"), preg_match('/^(?>a+)ab/', "aaab"), preg_match('/^a++b/', 'aab'), preg_match('/a$/D', "a\n"), preg_match('/a\z/', "a\n"), preg_match('/a\Z/', "a\n"), preg_match('/^b$/m', "a\nb\nc"), preg_match('/\Ab/m', "a\nb"), "\n";
var_dump(preg_match('/(/', 'a'), preg_replace('/[/', '', 'a'), preg_split('/(/', 'a'), preg_match('abc', 'abc'), preg_match('/a/k', 'a'), preg_last_error() !== 0);
var_dump(preg_match('/é/u', "\xff"), preg_last_error(), preg_last_error_msg(), preg_match('/a/', 'a'), preg_last_error());
preg_match('/(?<y>\d+)-(?P<m>\d+)(x)?/', 'on 2024-05', $m, PREG_OFFSET_CAPTURE); j($m);
preg_match('/(a)(b)?(c)?/', 'a', $m); j($m); preg_match('/(a)(b)?(c)?/', 'a', $m, PREG_UNMATCHED_AS_NULL); j($m); preg_match('/(a)(b)?(c)/', 'ac', $m); j($m); preg_match("/(?'n'z)/", 'z', $m); j($m);
preg_match_all('/(\w)(\d)?/', 'a1b', $m); j($m); preg_match_all('/(\w)(\d)?/', 'a1b', $m, PREG_SET_ORDER); j($m); echo preg_match_all('/x*/', 'axb'), "\n";
j(preg_split('/(,)\s*/', 'a, b,c', -1, PREG_SPLIT_DELIM_CAPTURE)); j(preg_split('//', 'abc', -1, PREG_SPLIT_NO_EMPTY)); j(preg_split('/\d/', 'a1b2c', 2)); j(preg_split('/ /', 'a b', -1, PREG_SPLIT_OFFSET_CAPTURE)); j(preg_split('//u', 'aé'));
j(preg_replace('/(a)(b)?/', '[$1|$2|\0|${1}x|$9]', 'ab a')); j(preg_replace(['/a/', '/b/'], ['b', 'c'], ['k' => 'ab', 'z'], -1, $n)); j($n); j(preg_replace('/a/', 'b', 'aaa', 2));
j(preg_replace_callback('/\d+/', fn($m) => $m[0] * 2, 'a1 b22', -1, $n)); j($n); j(preg_replace_callback_array(['/a/' => fn($m) => 'b', '/b/' => fn($m) => 'c'], 'ab'));
j(preg_replace('/[[:alpha:]]+/', 'X', 'ab1é')); j(preg_replace('/[^[:space:]\]]/', '.', "a ]b")); j(preg_replace('~\h+|\R~', '_', "a \t b\r\nc\nd")); j(preg_replace('/(?i)ab(?-i)c/', 'X', 'ABc ABC')); j(preg_replace('/a(?#note)b/', 'X', 'ab')); j(preg_replace('/a b # c/x', 'X', 'ab'));
j(preg_match('/^(\((?:[^()]|(?1))*\))$/', '(a(b)c)')); j(preg_match('/^(?|(a)|(b))\1$/', 'bb')); j(preg_match('/(?<q>[\'"]).*?\k<q>/', 'x"a"y')); j(preg_match('/a.c/', "a\rc")); j(preg_match('/a.c/', "a\nc")); j(preg_replace('/\bfoo\K\d/', '#', 'foo1 foo2'));
j(preg_match('/\d(?=px)(?!pxx)/', '4px')); j(preg_match('/(?<!\$)\b\d+/', '$5 7', $m)); j($m); j(preg_match('/a/', 'bab', $m, PREG_OFFSET_CAPTURE, 1)); j($m); j(preg_match('/^a/', 'ba', $m, 0, 1)); j(preg_match('/\Ga/', 'ba', $m, 0, 1)); j(preg_match('/a/A', 'ba'));
j(preg_quote('a.b*c?[d]#-/', '/')); j(preg_grep('/^a/', ['ab', 'x' => 'ba', 'c' => 'ac'])); j(preg_grep('/^a/', ['ab', 'ba'], PREG_GREP_INVERT)); j(preg_replace('/\pL+/u', 'W', 'été 1')); j(preg_replace('/./u', '.', 'aé€')); j(preg_replace('/[^\x20-\x7e]/', '?', "a\tb"));
j(preg_match('/^\S+@\S+\.\S+$/', "me@x.org\n")); j(preg_replace('/(?<=\d)(?=(\d{3})+$)/', ',', '1234567')); j(preg_match('/^[]a]+$/', ']a]')); j(preg_match('/a{,2}/', 'a{,2}')); j(preg_match('/^\w+$/', "caf\u{e9}")); j(preg_match('/^\w+$/u', "caf\u{e9}"));
