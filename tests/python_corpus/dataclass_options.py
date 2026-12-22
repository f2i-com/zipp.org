# dataclasses: field and class options, inheritance, slots, ordering and their errors.
import dataclasses as D, typing, copy, collections, functools, inspect
from dataclasses import dataclass, field, fields, asdict, astuple, replace, InitVar, KW_ONLY, FrozenInstanceError, make_dataclass, is_dataclass, MISSING
from typing import ClassVar, List, NamedTuple
def t(f):
    try: print(repr(f()))
    except Exception as e: print(type(e).__name__, "|", e)
@dataclass
class P:
    x: int
    y: int = 0
@dataclass
class L:
    a: int
    b: list = field(default_factory=list)
    c: int = field(default=3, repr=False, compare=False)
    d: int = field(init=False, default=9)
class SubP(P): pass
@dataclass
class P3(P):
    z: int = 5
@dataclass(frozen=True, order=True)
class F:
    x: int
    y: str = 'a'
@dataclass
class IV:
    x: int
    k: InitVar[int]
    m: InitVar[int] = 4
    cv: ClassVar[int] = 7
    total: int = 0
    def __post_init__(self, k, m): self.total = self.x + k + m
@dataclass(kw_only=True)
class K:
    a: int
    b: int = 2
@dataclass
class M:
    a: int
    _: KW_ONLY
    b: int = 2
    c: int
@dataclass
class E0: pass
@dataclass
class Big:
    a: int; b: int; c: int; d: int; e: int; f: int; g: int; h: int; i: int = 9; j: int = 10
for f in [
    lambda: P(1),
    lambda: P(1,2),
    lambda: P(x=1),
    lambda: P(y=2,x=1),
    lambda: P(),
    lambda: P(1,2,3),
    lambda: P(1,x=2),
    lambda: P(1,z=2),
    lambda: P(z=2),
    lambda: P(1,2,y=3),
    lambda: P(y=1),
    lambda: P(1,2,z=3),
    lambda: E0(),
    lambda: E0(1),
    lambda: E0(x=1),
    lambda: L(1),
    lambda: L(1,[2]),
    lambda: L(1,b=[2],c=5).c,
    lambda: L(1,d=5),
    lambda: L(1,2,3,4),
    lambda: L(1)==L(1,c=8),
    lambda: L(1).b is L(1).b,
    lambda: L(1).d,
    lambda: SubP(1),
    lambda: SubP(1,2)==P(1,2),
    lambda: P(1,2)==SubP(1,2),
    lambda: SubP(1,2)==SubP(1,2),
    lambda: SubP(1,q=2),
    lambda: P3(1),
    lambda: P3(1,2,3),
    lambda: P3(1,z=9),
    lambda: P3(1)==P(1),
    lambda: P(1)!=P(1),
    lambda: P(1)==1,
    lambda: P(1)<P(2),
    lambda: hash(P(1)),
    lambda: F(1),
    lambda: F(1)<F(2),
    lambda: F(1,'b')>F(1,'a'),
    lambda: sorted([F(3),F(1),F(2)]),
    lambda: F(1)<1,
    lambda: hash(F(1))==hash(F(1)),
    lambda: {F(1):2}[F(1)],
    lambda: setattr(F(1),'x',2),
    lambda: setattr(F(1),'q',2),
    lambda: delattr(F(1),'x'),
    lambda: F(1)<=F(1),
    lambda: F(1)>=F(2),
    lambda: IV(1,2),
    lambda: IV(1,2,3),
    lambda: IV(1),
    lambda: IV(1,k=5,m=6),
    lambda: IV(1,2,3,4,5),
    lambda: IV(1,2).m,
    lambda: IV(1,2).k,
    lambda: IV.cv,
    lambda: K(a=1),
    lambda: K(1),
    lambda: K(),
    lambda: K(b=1),
    lambda: K(a=1,b=3),
    lambda: K(1,2),
    lambda: M(1,c=3),
    lambda: M(1,2,c=3),
    lambda: M(1),
    lambda: M(1,b=2),
    lambda: M(c=1,a=2),
    lambda: Big(1,2,3,4,5,6,7,8),
    lambda: Big(1,2,3,4,5,6,7),
    lambda: Big(1,2,3,4,5,6,7,h=1,j=2),
    lambda: Big(*range(11)),
    lambda: Big(**{c:1 for c in 'abcdefgh'}),
    lambda: [f.name for f in fields(P)],
    lambda: [f.name for f in fields(IV(1,2))],
    lambda: fields(5),
    lambda: fields(int),
    lambda: is_dataclass(P),
    lambda: is_dataclass(P(1)),
    lambda: is_dataclass(5),
    lambda: is_dataclass(SubP),
    lambda: fields(L)[1].default_factory,
    lambda: field(metadata={'a':1}).metadata['a'],
    lambda: asdict(P(1)),
    lambda: asdict(L(1,[P(2)])),
    lambda: asdict(P({'k':P(1)},(P(2),))),
    lambda: asdict(5),
    lambda: asdict(P),
    lambda: asdict(P(1),dict_factory=lambda x: x),
    lambda: astuple(P(1)),
    lambda: astuple(P([P(1)],{'a':P(3)})),
    lambda: astuple(P(1),tuple_factory=list),
    lambda: astuple(5),
    lambda: asdict(IV(1,2)),
    lambda: list(asdict(collections.OrderedDict() and P(1) or P(collections.OrderedDict(a=1)))['x'].items()),
    lambda: replace(P(1),x=5),
    lambda: replace(P(1),z=5),
    lambda: replace(L(1),d=5),
    lambda: replace(L(1),a=4),
    lambda: replace(IV(1,2),x=5),
    lambda: replace(IV(1,2),x=5,k=1),
    lambda: replace(5),
    lambda: replace(F(1),y='z'),
    lambda: copy.replace(P(1),x=9),
    lambda: replace(P(1),2),
    lambda: P.__match_args__,
    lambda: K.__match_args__,
    lambda: M.__match_args__,
    lambda: IV.__match_args__,
    lambda: L.__match_args__,
    lambda: P.__init__.__qualname__,
    lambda: P.__init__.__name__,
    lambda: str(inspect.signature(P)) if 0 else 1,
    lambda: P.__hash__,
    lambda: 'y' in P.__dict__,
    lambda: 'b' in L.__dict__,
    lambda: P.y,
    lambda: L.b,
    lambda: field(default=1,default_factory=list),
    lambda: field(1),
    lambda: P(1).__eq__(5),
    lambda: make_dataclass('X',['a',('b',int),('c',int,5)])(1,2),
    lambda: make_dataclass('X',['a'],namespace={'f':lambda s: s.a*2})(4).f(),
    lambda: make_dataclass('X',['a','a']),
    lambda: make_dataclass('X',['1a']),
    lambda: make_dataclass('Y',[('z',int,3)],bases=(P,))(1),
    lambda: make_dataclass('X',['a'],frozen=True)(1).__setattr__('a',3),
]: t(f)
def bad1():
    @dataclass
    class A: x: int = 1; y: int
def bad2():
    @dataclass
    class A: x: list = []
def bad3():
    @dataclass(frozen=True)
    class A(P): pass
def bad4():
    @dataclass
    class A(F): pass
def bad5():
    @dataclass(order=True,eq=False)
    class A: x: int
def bad6():
    @dataclass(order=True)
    class A:
        x: int
        def __lt__(s,o): return 1
def bad7():
    @dataclass
    class A: x = field()
def bad8():
    @dataclass(frozen=True)
    class A:
        x: int
        def __setattr__(s,k,v): pass
def bad9():
    @dataclass(5)
    class A: pass
def bad10():
    @dataclass(unsafe_hash=True)
    class A:
        x: int
        def __hash__(s): return 1
def bad11():
    @dataclass
    class A: x: InitVar[list] = field(default_factory=list)
for b in (bad1,bad2,bad3,bad4,bad5,bad6,bad7,bad8,bad9,bad10,bad11): t(b)
def s1():
    @dataclass(slots=True)
    class A:
        x: int
        y: int = 3
    a=A(1); r=[a, A.__slots__, hasattr(a,'__dict__')]
    try: a.q=1
    except AttributeError as e: r.append('AE')
    return r, a==A(1), replace(a,x=2), A.__qualname__
t(s1)
def s2():
    @dataclass(eq=False)
    class A: x: int
    a=A(1); return a==A(1), a==a, hash(a)==hash(a)
t(s2)
def s3():
    @dataclass(unsafe_hash=True)
    class A: x: int; y: int = field(default=1,hash=False)
    return hash(A(1))==hash(A(1,5)), hash(A(1))==hash((1,))
t(s3)
def s4():
    @dataclass
    class N:
        v: int
        nx: 'N' = None
    n=N(1); n.nx=n; return n
t(s4)
def s5():
    @dataclass
    class A:
        x: int
        def __repr__(self): return 'mine'
        def __eq__(self,o): return True
    return A(1), A(1)==5, A.__hash__
t(s5)
def s6():
    log=[]
    @dataclass
    class A:
        x: int
        y: int = 1
        def __setattr__(self,k,v): log.append((k,v)); object.__setattr__(self,k,v)
    a=A(5); return a, log
t(s6)
def s7():
    @dataclass
    class A:
        x: int
    class B(A):
        @property
        def x(self): return self._x*2
        @x.setter
        def x(self,v): self._x=v
    A(1); A(2); b=B(3); return b, b.x, b.__dict__, B(4).x, A(7)
t(s7)
def s8():
    @dataclass
    class A:
        x: int
        def __post_init__(self): self.y=self.x*2
    class B(A):
        def __post_init__(self): super().__post_init__(); self.z=1
    b=B(2); return b, b.y, b.z
t(s8)
def s9():
    @dataclass
    class A:
        x: int
        def __init__(self, q): self.x=q+1
    return A(1), A(q=5)
t(s9)
def s10():
    @dataclass
    class Base:
        x: int = 15
        y: int = 0
    @dataclass
    class C(Base):
        z: int = 10
        x: int = 1
    return C(), C(5), [f.name for f in fields(C)]
t(s10)
def s11():
    @dataclass
    class A:
        x: int
        y: "ClassVar[int]" = 5
        z: 'InitVar[int]' = 6
        def __post_init__(self,z): self.q=z
    return A(1), A(1,2).q, [f.name for f in fields(A)]
t(s11)
def s12():
    class NT(NamedTuple): a: int; b: object
    @dataclass
    class A: x: object
    r=asdict(A(NT(1,A(2)))); return r, type(r['x']).__name__, astuple(A(NT(1,A(2)))), asdict(A(collections.defaultdict(list,{'a':[A(1)]})))
t(s12)
def s13():
    p=P([1,2]); d=asdict(p); d['x'].append(3); return p, asdict(P({1,2}))
t(s13)
def s14():
    m=P(1,2)
    match m:
        case P(a,b): return a,b
t(s14)
def s15():
    @dataclass
    class A:
        x: int
        def m(self): return super().__repr__()[:5]
    return A(1).m(), copy.copy(P(1)), copy.deepcopy(P([1])), P(x=1).__dict__, vars(P(1))
t(s15)
@functools.total_ordering
@dataclass
class TO:
    a: int
    def __lt__(self,o): return self.a<o.a
t(lambda: (TO(1)<=TO(2), TO(1)>TO(2)))
print(repr(fields(P)[1])[:60], fields(P)[0].name)
for i in range(3):
    P(i); L(i); F(i)
print(sum(P(i,i).x+P(i).y for i in range(3000)))
