# locals(), globals(), vars() and dir() in modules, functions, classes and comprehensions.
import sys
g1 = 1
def f(a, b=2, *args, k=3, **kw):
    x = a + b
    if a > 100: never = 1
    del b
    return locals()
print(f(1, 2, 9, z=4))
def g():
    v = 1
    def inner():
        w = v + 1
        return sorted(locals().items()), sorted(vars()), dir()
    return inner()
print(g())
print('%(name)s is %(age)d' % (lambda name, age: locals())('Bob', 5))
def fmt(name, n): return '{name}-{n}'.format(**locals())
print(fmt('q', 3))
def comp():
    y = 3
    return [i for i in range(1)]
class K:
    a = 1
    names = sorted(n for n in locals() if not n.startswith('_'))
    locals()['injected'] = 5
print(K.names, K.injected)
print('g1' in locals(), 'g1' in globals(), 'g1' in vars(), 'g1' in dir(), locals() is not None)
globals()['made'] = 7
print(made)
locals()['made2'] = 8
print(made2)
def shadow(locals): return locals()
print(shadow(lambda: 'mine'))
def outer(vars=5): return sorted(locals())
print(outer())
def gen():
    q = 1
    yield locals()
print(next(gen()))
def cellv():
    c = 1
    def h(): return c
    c = 2
    return locals()['c'], sorted(locals())
print(cellv())
G = globals
print('g1' in G())
def nothing(): return locals()
print(nothing(), nothing() is nothing())
def snap():
    d = locals(); z = 1; return d, sorted(locals())
print(snap())
try: print(dir(5)[:2], len(vars(K)) > 3)
except Exception as e: print(e)
