<?php
ob_start(fn($s) => preg_replace('/ in \S.* on line/', ' in F on line', $s));
trigger_error('plain'); trigger_error('w', E_USER_WARNING); trigger_error('d', E_USER_DEPRECATED); @trigger_error('quiet', E_USER_WARNING);
echo json_encode(error_get_last()['message']), json_encode(error_get_last()['type']), "\n"; error_clear_last(); var_dump(error_get_last());
var_dump(set_error_handler(function ($no, $msg, $file, $line) { echo "[$no|$msg|", is_string($file), "|$line]\n"; return $msg !== 'pass'; }));
trigger_error('a', E_USER_NOTICE); @trigger_error('b', E_USER_WARNING); trigger_error('pass', E_USER_WARNING); trigger_error('c', E_USER_WARNING); echo "after\n";
var_dump(error_get_last() === null ? null : error_get_last()['message']);
class H { static function h($n, $m) { echo "static $m\n"; } function i($n, $m) { echo "inst $m\n"; throw new ErrorException($m, 0, $n, 'F', 9); } }
var_dump(is_object(set_error_handler('H::h'))); trigger_error('x'); set_error_handler([new H, 'i'], E_USER_WARNING); trigger_error('only-notice'); try { trigger_error('y', E_USER_WARNING); } catch (ErrorException $e) { echo $e->getMessage(), $e->getSeverity(), $e->getLine(), "\n"; }
restore_error_handler(); trigger_error('back'); restore_error_handler(); restore_error_handler(); trigger_error('none');
try { trigger_error('bad', 5); } catch (ValueError $e) { echo $e->getMessage(), "\n"; } error_reporting(E_ALL & ~E_USER_NOTICE); trigger_error('hidden'); set_error_handler(function ($n, $m) { echo "H $m\n"; }); trigger_error('hidden2'); restore_error_handler(); error_reporting(E_ALL);
function f() { trigger_error('in f', E_USER_WARNING); } f();
var_dump(set_exception_handler(function ($e) { echo 'EH:', get_class($e), $e->getMessage(), "\n"; }));
