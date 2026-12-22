# time and datetime: calendar fields, the strftime codes every platform has, strptime and struct_time.
import time, datetime
from datetime import date, datetime as DT, timedelta, timezone, time as T
def t(f):
    try: print(repr(f()))
    except Exception as e: print(type(e).__name__, "|", e)
codes = 'aAbBcCdDeFgGhHIjmMnprRStTuUVwWxXyY%'
moments = [0, 951782400, 978307199, 1078012799, 1230768000, 1262304000, 1483228799, 1704067200, 1709208000, 1735603200, 4102444800, 1700000000.75]
for s in moments:
    g = time.gmtime(s)
    print(tuple(g), g.tm_year, g.tm_yday, g.tm_gmtoff)
    print('|'.join(time.strftime('%' + c, g) for c in codes))
print(time.gmtime(0))
for f in ['x%%y', '', 'no codes', 'é%Y日']:
    t(lambda: time.strftime(f, time.gmtime(1704067200 + 86400 * 5)))
for a in [(2024, 1, 1), (2024, 13, 1, 0, 0, 0, 0, 1, 0), (2024, 0, 0, 0, 0, 0, 0, 0, 0), (2024, 1, 1, 24, 0, 0, 0, 1, 0), [2024, 1, 1, 0, 0, 0, 0, 1, 0], (2024, 1, 1, 0, 60, 0, 0, 1, 0), (2024, 1, 1, 0, 0, 62, 0, 1, 0), (2024, 1, 32, 0, 0, 0, 0, 1, 0), (2024, 1, 1, 0, 0, 0, 9, 1, 0), (2024, 1, 1, 0, 0, 0, 0, 367, 0)]:
    t(lambda: time.strftime('%Y-%m-%d %H:%M:%S %a %j', a))
d = DT(2024, 2, 29, 13, 5, 9, 1234, tzinfo=timezone(timedelta(hours=5, minutes=30)))
n = DT(2023, 1, 1, 0, 0, 0)
for x in [d, n, date(2023, 12, 31), date(2021, 1, 3), T(7, 8, 9, 5)]:
    print('|'.join(x.strftime('%' + c) for c in codes + 'fzZ'))
    t(lambda: x.strftime('%:z %f %%f %U-%W-%V'))
    t(lambda: f'{x:%d %C %D}')
t(lambda: d.strftime(format='%Y'))
for s, f in [('2024-02-29 13:05:09.5', '%Y-%m-%d %H:%M:%S.%f'), ('29 Feb 2024', '%d %b %Y'), ('Thu 29 February 24', '%a %d %B %y'), ('2024-060', '%Y-%j'), ('2024 10 1', '%Y %U %w'), ('2024 10 Mon', '%Y %W %a'), ('2020-W53-5', '%G-W%V-%u'), ('2021-W53-5', '%G-W%V-%u'), ('12:30 PM', '%I:%M %p'), ('12:30 am', '%I:%M %p'), ('1/2/70', '%x'), ('10:11:12', '%X'), ('Thu Feb 29 13:05:09 2024', '%c'),
  ('2024-01-01T00:00:00+0530', '%Y-%m-%dT%H:%M:%S%z'), ('2024-01-01T00:00:00-05:30:15', '%Y-%m-%dT%H:%M:%S%z'), ('2024-01-01Z', '%Y-%m-%d%z'), ('UTC 2024', '%Z %Y'), ('2024-13-01', '%Y-%m-%d'), ('2023-02-29', '%Y-%m-%d'), ('2024-01-01x', '%Y-%m-%d'), ('2024', '%Y-%m'), ('5', '%Q'), ('5', '%'), ('a  b', 'a b'), ('29 Feb', '%d %b'), ('10%', '%d%%'), (' 7', '%d'), ('2024-01-01 24:00', '%Y-%m-%d %H:%M'), ('1', '%V'), ('2024 1 1', '%Y %V %u')]:
    t(lambda: DT.strptime(s, f)); t(lambda: tuple(time.strptime(s, f)))
t(lambda: DT.strptime(5, '%Y'))
t(lambda: time.strptime('2024', 5))
t(lambda: time.strptime('Thu Feb 29 13:05:09 2024'))
t(lambda: DT.strptime('2024-01-01T00:00:00+0530', '%Y-%m-%dT%H:%M:%S%z').utcoffset())
t(lambda: time.asctime(time.gmtime(0)))
t(lambda: time.asctime((2024, 2, 9, 1, 2, 3, 4, 40, 0)))
s = time.struct_time((2024, 1, 2, 3, 4, 5, 6, 7, 0))
t(lambda: s)
t(lambda: s.tm_mon)
t(lambda: s[2:4])
t(lambda: s == (2024, 1, 2, 3, 4, 5, 6, 7, 0))
t(lambda: time.struct_time((1, 2)))
t(lambda: isinstance(s, tuple))
t(lambda: s.tm_zone)
t(lambda: len(s))
t(lambda: time.mktime(time.localtime(1700000000)) == 1700000000.0)
t(lambda: time.localtime(0) == time.localtime(0.9))
t(lambda: time.ctime(5) == time.asctime(time.localtime(5)))
t(lambda: time.gmtime('x'))
t(lambda: time.gmtime(None).tm_year >= 2024)
t(lambda: time.localtime().tm_year >= 2024)
t(lambda: len(time.strftime('%Y')))
t(lambda: isinstance(time.timezone, int) and len(time.tzname) == 2)
t(lambda: time.daylight in (0, 1))
t(lambda: time.strftime('%Y', d.timetuple()))
t(lambda: time.gmtime(float('nan')))
