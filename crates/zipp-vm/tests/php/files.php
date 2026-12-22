<?php
// Files on disk: what is written is there for the next reader, an include reads the file as it is now.
error_reporting(0);
$d = sys_get_temp_dir() . '/zipp-files-' . getmypid() . '-' . bin2hex(random_bytes(4));
var_dump(mkdir($d), is_dir($d), mkdir($d), rmdir($d . '/no'));
$f = "$d/a.txt";
var_dump(file_put_contents($f, "one\ntwo\n"), file_put_contents($f, ['th', 'ree'], FILE_APPEND), file_get_contents($f), file($f, FILE_IGNORE_NEW_LINES), filesize($f));
var_dump(file_get_contents($f, false, null, 4, 3), file_get_contents($f, offset: 9), file_exists($f), is_file($f), is_writable($f));
$h = fopen($f, 'r+'); fwrite($h, 'ONE'); var_dump(file_get_contents($f)); fseek($h, 0, SEEK_END); fwrite($h, "\nend"); fflush($h);
var_dump(file_get_contents($f), fclose($h), fopen($f, 'x'), fopen("$d/none", 'r'));
$h = fopen($f, 'a+'); fwrite($h, '!'); fseek($h, 0); var_dump(fread($h, 3)); fwrite($h, '?'); fclose($h); var_dump(file_get_contents($f));
$h = fopen($f, 'c+'); fwrite($h, 'two'); fclose($h); var_dump(substr(file_get_contents($f), 0, 7));
$h = fopen($f, 'w'); fwrite($h, 'short'); fclose($h); var_dump(file_get_contents($f), md5_file($f) === md5('short'), hash_file('crc32b', $f));
var_dump(touch($f, 1000000000), filemtime($f)); clearstatcache();
var_dump(is_bool(touch($f, PHP_INT_MAX)), is_bool(touch($f, PHP_INT_MIN)));
var_dump(copy($f, "$d/b.txt"), rename("$d/b.txt", "$d/c.txt"), file_exists("$d/b.txt"), scandir($d));
$h = opendir($d); $l = []; while (($n = readdir($h)) !== false) $l[] = $n; closedir($h); sort($l); echo implode(' ', $l), "\n";
echo implode(' ', array_map('basename', glob("$d/*.txt"))), "\n";
// Rewritten with a text of the same size, faster than the file system's clock ticks.
$i = "$d/inc.php"; $seen = [];
foreach (['one', 'two', 'six', 'ten'] as $w) { file_put_contents($i, "<?php return '$w';"); $seen[] = include $i; }
file_put_contents($i, "<?php return 'three';"); $seen[] = include $i; echo implode(' ', $seen), "\n";
$h = fopen($i, 'w'); fwrite($h, "<?php return 'open';"); fflush($h); echo include $i, "\n"; fclose($h);
var_dump(include "$d/none.php", unlink($f), unlink($i), unlink("$d/c.txt"), rmdir($d), file_exists($d));
