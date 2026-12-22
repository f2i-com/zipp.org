# urllib.parse results, deleting an unbound name, and title case.
import urllib.parse as u
print(repr(u.urlparse('http://a:1/b;c?d#e')), u.urlsplit('http://x/y?z'))
print(u.urlparse('//h/p').geturl(), u.urlparse('http://U:p@H:80/').hostname)
print(u.parse_qs('a=1&a=2&b='), u.urldefrag('http://a/b#c'))
r = u.urlparse('http://a/b'); print(r._replace(path='/z').geturl(), r == ('http','a','/b','','',''), r[1], len(r), r.port)
def f():
    x = 1
    del x
    try: del x
    except UnboundLocalError as e: print(e)
    try: print(x)
    except UnboundLocalError as e: print(e)
    y = 1
    def g():
        nonlocal y
        del y
        try: del y
        except NameError as e: print(type(e).__name__, e)
    g()
f()
try:
    del zz
except NameError as e: print(e)
print('ΑΣ ΣΑΣ'.title(), "they're bill's".title(), 'ΑΣ'.lower(), 'ὈΔΥΣΣΕΎΣ'.lower(), 'ΑΣ'.swapcase(), 'ΑΣ'.capitalize(), 'ß'.title(), 'ǆ'.title(), 'ŉ'.upper(), 'İ'.lower(), 'ﬁ'.title(), 'a1b'.title(), 'ΑΣ1'.title())
class R:
    def __repr__(s): return '<%s %d>' % ('r', 1)
print('%s-%r-%s' % (R(), R(), 5), '%(a)s %(b)s' % {'a': R(), 'b': R()})
