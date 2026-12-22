<?php
ob_start(fn($s) => preg_replace('/#\d+ \(/', '# (', $s));
$i = (new DateTime('2020-01-31 10:00'))->diff(new DateTime('2024-03-01 09:30:15.5'));
var_dump($i); echo json_encode($i), "\n"; print_r($i);
echo $i->format('%Y|%y|%M|%m|%D|%d|%H|%h|%I|%i|%S|%s|%F|%f|%a|%R|%r|%%|%z|%'), "\n";
$j = DateInterval::createFromDateString('-1 day +2 hours'); var_dump($j); echo json_encode($j), $j->d, "\n"; echo $j->format('%d %h %a %R'), "\n";
$k = new DateInterval('P1Y2M3W4DT5H6M7S'); var_dump($k);
foreach (['P', 'PT', 'P1', '1D', 'P1DT', 'P-1D', 'P0001-02-03T04:05:06', 'P1.5D', 'PT1.5S', 'P1W2D', '', 'P1H'] as $s) { try { $x = new DateInterval($s); echo $s, ' ', $x->format('%y %m %d %h %i %s'), "\n"; } catch (Exception $e) { echo get_class($e), ': ', $e->getMessage(), "\n"; } }
try { var_dump(DateInterval::createFromDateString('garbage')); } catch (Throwable $e) { echo get_class($e), $e->getMessage(), "\n"; }
$p = new DatePeriod(new DateTime('2024-01-30'), new DateInterval('P1M'), 3); foreach ($p as $n => $d) echo $n, get_class($d), $d->format(' Y-m-d'), "\n";
$p = new DatePeriod(new DateTimeImmutable('2024-01-01'), new DateInterval('P1D'), new DateTime('2024-01-04'), DatePeriod::EXCLUDE_START_DATE); foreach ($p as $n => $d) echo $n, get_class($d), $d->format(' Y-m-d'), "\n";
var_dump($p->start == new DateTime('2024-01-01'), $p->recurrences, $p->include_start_date, $p->getEndDate()->format('c'), $p->getRecurrences());
echo serialize(new DateInterval('P1D')), "\n"; var_export(new DateInterval('P1D')); echo serialize($j), "\n";
$c = clone $i; $c->d = 99; echo $i->d, $c->d, "\n"; var_dump(@($i == $c));
var_dump(isset($i->days), $i->days, $k instanceof DateInterval);
echo (new DateTime('2024-01-31'))->add(DateInterval::createFromDateString('last day of next month'))->format('c'), "\n";
echo (new DateTime('2024-01-31'))->sub(new DateInterval('P1M'))->format('c'), "\n";
$z = new DateInterval('PT0S'); $z->f = 0.5; echo (new DateTime('2024-01-31'))->add($z)->format('c u'), (new DateTime('2024-01-31'))->sub($z)->format('c u'), "\n";
echo (new DateTime('2024-01-31'))->setISODate(2024, 1)->format('c'), (new DateTime('2024-01-31'))->setISODate(2020, 53, 7)->format('c'), "\n";
foreach (['DateTime', 'DateTimeImmutable'] as $c) try { echo json_encode((new $c('2024-01-31'))->modify('garbage')), "\n"; } catch (Throwable $e) { echo get_class($e), $e->getMessage(), "\n"; }
var_dump(@date_modify(new DateTime, 'garbage'), new DatePeriod(new DateTime('2024-01-30 UTC'), new DateInterval('P1M'), 3));
