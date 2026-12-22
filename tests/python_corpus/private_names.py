# Private names: __x in a class body is _Class__x wherever it is written.
def t(f):
    try: print(repr(f()))
    except Exception as e: print(type(e).__name__, "|", e)
def show(**kw): return kw
__g = 'module g'
class A:
    __p = 1
    __q: int = 5
    __d__ = 'dunder'
    _s = 's'
    ___t = 3
    __u_ = 4
    def __init__(self, __arg=9): self.__x = __arg
    def __priv(self): return 'A.priv'
    def call(self): return self.__priv(), self.__x, self.__p, self.__d__, self.___t, self.__u_
    def kw(self): return show(__k=1, k2=2)
    def param(self, __a, *, __b=2): return __a, __b
    def kwparam(self): return self.param(__a=1, __b=3)
    def loc(self):
        __l = 1
        f = lambda __z: __z + __l
        return f(2), sorted(locals())
    def nl(self):
        __c = 0
        def inc():
            nonlocal __c
            __c += 1
            return __c
        inc(); return inc()
    def gl(self):
        global __made
        __made = 'made'
        return __made
    def comp(self): return [__i for __i in range(3)]
    def readg(self): return __g
    def exc(self):
        try: raise ValueError('v')
        except ValueError as __e: return str(__e)
    def delete(self):
        self.__tmp = 1; del self.__tmp
        return hasattr(self, '_A__tmp')
    def aug(self): self.__x += 1; return self.__x
    def imp(self):
        import json as __j
        return __j.dumps(1)
    def match(self, v):
        match v:
            case {'a': __m, **__rest}: return __m, __rest
            case [__h, *__t]: return __h, __t
    def fstr(self): return f'{self.__x} {self.__x=}'
    class __Inner:
        __z = 7
        def get(self): return self.__z
    @staticmethod
    def __st(): return 'static'
    def callst(self): return self.__st(), A.__st(), self.__Inner().get()
    @property
    def pr(self): return self.__x
    @pr.setter
    def pr(self, v): self.__x = v
class B(A):
    def __init__(self): super().__init__(1); self.__x = 2
    def __priv(self): return 'B.priv'
    def both(self): return self.call(), self.__x, self.__priv()
class _U:
    def f(self): self.__x = 1; return sorted(vars(self))
class __:
    def f(self): self.__x = 1; return sorted(vars(self))
class __Lead:
    def f(self): self.__x = 1; return sorted(vars(self))
class Sl:
    __slots__ = ('__a', 'b', '__c__')
    def __init__(self): self.__a = 1; self.b = 2
    def get(self): return self.__a
a = A(); b = B()
for f in [a.call, b.both, lambda: sorted(vars(b)), lambda: a._A__x, lambda: a.__x, lambda: a.kw(), lambda: a.param(1), lambda: a.param(_A__a=1), lambda: a.param(__a=1), a.kwparam, a.loc, a.nl, a.gl, lambda: _A__made, a.comp, a.readg, a.exc, a.delete, a.aug, a.imp, lambda: a.match({'a':1,'b':2}), lambda: a.match([1,2,3]), a.fstr, a.callst, lambda: a.pr, lambda: setattr(a,'pr',5), lambda: a.pr,
  lambda: _U().f(), lambda: __().f(), lambda: __Lead().f(), lambda: Sl().get(), lambda: Sl.__slots__, lambda: Sl()._Sl__a, lambda: setattr(Sl(),'__a',1),
  lambda: A._A__priv.__name__, lambda: A._A__priv.__qualname__, lambda: A._A__Inner.__name__, lambda: A._A__Inner, lambda: [k for k in vars(A) if '__' in k and not k.endswith('__')], lambda: A.__annotations__, lambda: getattr(a, '__x', 'no'), lambda: B(1)]: t(f)
print(__g)
