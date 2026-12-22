<?php
error_reporting(0);
printf("%.1f %.2f %.0f %.0f %.2f %.1f\n", 0.25, 0.125, 0.5, 2.5, 1.005, 0.35);
printf("[%5d|%-5d|%05d|%+d|%x|%X|%o|%b|%c|%e|%.3E|%g|%G|%s|%'*10s|%-10s|%.2s|%%|%u]\n", 42, 42, -42, 42, 255, 255, 8, 5, 65, 1234.5678, 0.00012345, 0.00001234, 1e20, true, 'pad', 'left', 'cut', -1);
printf("%2\$s %1\$04d %1\$s\n", 7, 'x'); try { printf('%d %d', 1); } catch (ArgumentCountError $e) { echo $e->getMessage(), "\n"; } try { printf('%z', 1); } catch (ValueError $e) { echo $e->getMessage(), "\n"; }
var_dump(round(1.005, 2), round(9.5, 0, PHP_ROUND_HALF_DOWN), round(1.955, 2), round(5.055, 2), round(-1.005, 2), round(1234.5678, -2), round(2.5), round(-2.5), round(3.5, 0, PHP_ROUND_HALF_EVEN), round(2.5, 0, PHP_ROUND_HALF_ODD), round(5), round(15, -1), round(1e20), round(0.285, 2), round(1.45, 1), round(1241757, -3), round(NAN), round(INF));
var_dump(number_format(-0.4), number_format(PHP_INT_MAX), number_format(1.005, 2), number_format(0.125, 2), number_format(1234567.891, 2, ',', '.'), number_format(-1234.5), number_format(0.5), number_format(1234.5678, 3, '', ''), number_format(999.999, 2), number_format(-0.001, 2), number_format(1e15, 0, '', ' '));
var_dump(floor(-1.5), ceil(-0.5), floor(5), intdiv(-7, 2), fdiv(1, 0), fmod(-7.5, 2), 7 % -3, -7 % 3, 2 ** 63, 2 ** 62, 2 ** -1, (-2) ** 3, 0 ** 0, 10 ** 18, 10 ** 19, sqrt(2), pi(), log(8, 2), exp(1), hypot(3, 4));
