<?php
// Streams in memory: position, end of file, modes and the functions on them.
error_reporting(0);
$s = fopen('php://memory', 'w+');
var_dump(fwrite($s, "one\ntwo\r\nthree"), ftell($s), feof($s), rewind($s), fgets($s), fgets($s, 3), fgets($s), fgets($s), feof($s), fgets($s), fread($s, 4));
var_dump(fseek($s, 4), fgetc($s), fseek($s, -5, SEEK_END), fread($s, 100), feof($s), fseek($s, 0, SEEK_END), feof($s), fread($s, 1), feof($s), fseek($s, -1), ftell($s));
var_dump(fseek($s, 20), ftell($s), fwrite($s, 'x'), rewind($s), bin2hex(stream_get_contents($s)));
var_dump(ftruncate($s, 5), rewind($s), stream_get_contents($s), stream_get_contents($s, 2, 1), stream_get_contents($s, -1, 3), fstat($s)['size']);
var_dump(fclose($s), is_resource($s), gettype($s));
try { fread($s, 1); } catch (TypeError $e) { echo $e->getMessage(), "\n"; }
try { fread('no', 1); } catch (TypeError $e) { echo $e->getMessage(), "\n"; }
$s = fopen('php://temp', 'r+');
var_dump(fputcsv($s, ['a', 'b c', 'd"e', "f\ng", 1.5, null, true, 'x,y'], ',', '"', ''), fputcsv($s, ['1;2', "q'r"], ';', "'", ''));
rewind($s); echo stream_get_contents($s); rewind($s);
var_dump(fgetcsv($s, null, ',', '"', ''), fgetcsv($s, null, ';', "'", ''), fgetcsv($s, null, ',', '"', ''));
var_dump(fprintf($s, '%05.1f|%s', 3.14159, 'z'), stream_get_meta_data($s)['mode'], stream_get_meta_data($s)['seekable']);
$t = fopen('php://memory', 'w+'); rewind($s); var_dump(stream_copy_to_stream($s, $t, 6, 1)); rewind($t); var_dump(stream_get_contents($t));
rewind($t); var_dump(stream_get_line($t, 10, ' '), stream_get_line($t, 2, 'q'), get_resource_type($t));
foreach (["a,b\n", '"a ""b"" c",d', "x,,\"\"", 'a"b,"c"d', '" sp ", t'] as $l) echo json_encode(str_getcsv($l, ',', '"', '')), "\n";
var_dump(file_get_contents('data:text/plain;base64,SGVsbG8='), file_get_contents('data:,a%20b'), stream_get_contents(fopen('data:,xyz', 'r')));
var_dump(fopen('php://nothing', 'r'), file_get_contents('/no/such/file'), fopen('/no/such/file', 'r'));
$r = fopen('php://memory', 'r'); var_dump(fwrite($r, 'x'));
file_put_contents('php://output', "to output\n"); fwrite(fopen('php://output', 'w'), "again\n");
