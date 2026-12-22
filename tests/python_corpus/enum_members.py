# enum: auto, aliases, flags and their boundaries, _missing_, _generate_next_value_, mixed-in types and __prepare__.
import enum, copy, pickle, json
from enum import Enum, IntEnum, StrEnum, Flag, IntFlag, auto, unique
def t(f):
    try: print(repr(f()))
    except Exception as e: print(type(e).__name__, "|", e)
class C(Enum):
    RED=1; GREEN=2; BLUE=3; CRIMSON=1
class A(Enum):
    X=auto(); Y=auto(); Z=10; W=auto(); V=X
class F(Flag):
    R=auto(); W=auto(); X=auto(); RW=R|W; ALL=R|W|X; NONE=0
class IF(IntFlag):
    A=1; B=2; AB=3; C=8
class S(StrEnum):
    ONE=auto(); Two=auto(); T='x'
class I(IntEnum):
    A=1; B=5
class M(str,Enum):
    A='a'; B='b'
class N(int,Enum):
    A=1; B=2
class Names(Enum):
    def _generate_next_value_(name,start,count,last_values): return name.lower()+str(count)+str(last_values)
    P=auto(); Q=auto()
class Miss(Enum):
    A=1; B=2
    @classmethod
    def _missing_(cls,v):
        if v=='b': return cls.B
        return None
class Planet(Enum):
    EARTH=(5.9,6.3); MARS=(0.6,3.3)
    def __init__(self,mass,radius): self.mass=mass; self.radius=radius
    @property
    def d(self): return self.mass/self.radius
class Co(Enum):
    def __new__(cls,value,label):
        o=object.__new__(cls); o._value_=value; o.label=label; return o
    A=(1,'one'); B=(2,'two')
class Und(Enum):
    _x=1; A=2; __p=3
class Tup(Enum):
    A=(auto(),'x'); B=(auto(),'y')
class Expr(Enum):
    A=auto(); B=A+4; C=auto()
class Inv(Flag):
    A=auto(); B=auto(); C=auto(); NOTA=B|C
class Fn(Enum):
    A=1
    def m(self): return self.name, self.value, self
    @staticmethod
    def s(): return 5
    @classmethod
    def c(cls): return cls.A
    def __str__(self): return 'fn:'+self.name
for f in [
    lambda: C.RED,
    lambda: str(C.RED),
    lambda: C(1),
    lambda: C(9),
    lambda: C['RED'],
    lambda: C['q'],
    lambda: list(C),
    lambda: len(C),
    lambda: C.CRIMSON,
    lambda: C.CRIMSON is C.RED,
    lambda: list(C.__members__.items()),
    lambda: C,
    lambda: C.RED.name,
    lambda: C.RED.value,
    lambda: C.RED._name_,
    lambda: C.RED._value_,
    lambda: C.RED in C,
    lambda: 1 in C,
    lambda: 9 in C,
    lambda: 'RED' in C,
    lambda: C.RED==1,
    lambda: C.RED==C.RED,
    lambda: C.RED!=C.BLUE,
    lambda: C.RED<C.BLUE,
    lambda: {C.RED:1}[C(1)],
    lambda: hash(C.RED)==hash('RED'),
    lambda: isinstance(C.RED,C),
    lambda: type(C.RED),
    lambda: bool(C.RED),
    lambda: f'{C.RED}',
    lambda: '%s'%C.RED,
    lambda: setattr(C,'RED',5),
    lambda: delattr(C,'RED'),
    lambda: setattr(C.RED,'value',3),
    lambda: list(reversed(C)),
    lambda: C.NOPE,
    lambda: C.RED.foo,
    lambda: C(1,2),
    lambda: C(),
    lambda: copy.copy(C.RED) is C.RED,
    lambda: copy.deepcopy(C.RED) is C.RED,
    lambda: C.RED.BLUE,
    lambda: list(A),
    lambda: A.V,
    lambda: [m.value for m in A],
    lambda: F.RW,
    lambda: list(F),
    lambda: len(F),
    lambda: list(F.RW),
    lambda: list(F.ALL),
    lambda: F.R|F.W,
    lambda: F.R|F.X,
    lambda: (F.R|F.X).name,
    lambda: (F.R|F.X).value,
    lambda: F.R&F.W,
    lambda: F.NONE,
    lambda: ~F.R,
    lambda: ~F.NONE,
    lambda: F.R^F.RW,
    lambda: F.R in F.RW,
    lambda: F.X in F.RW,
    lambda: bool(F.NONE),
    lambda: bool(F.R),
    lambda: len(F.ALL),
    lambda: F(3),
    lambda: F(0),
    lambda: F(5),
    lambda: F(16),
    lambda: F(-1),
    lambda: str(F.R|F.X),
    lambda: str(F.RW),
    lambda: list(F.__members__),
    lambda: F.R|1,
    lambda: 1|F.R,
    lambda: F.R==1,
    lambda: F['RW'],
    lambda: F.R.value|2,
    lambda: F.RW is F.R|F.W,
    lambda: hash(F.R)==hash(1),
    lambda: F.R<F.W,
    lambda: F.R in F,
    lambda: 3 in F,
    lambda: list(F(0)),
    lambda: F('x'),
    lambda: isinstance(F.R|F.X,F),
    lambda: 1 in F.R,
    lambda: IF.A|IF.B,
    lambda: list(IF),
    lambda: list(IF.AB),
    lambda: len(IF),
    lambda: IF(11),
    lambda: IF(4),
    lambda: IF(5),
    lambda: IF(0),
    lambda: ~IF.A,
    lambda: IF.A|4,
    lambda: 4|IF.A,
    lambda: IF.A&IF.B,
    lambda: IF.A+IF.B,
    lambda: str(IF.A),
    lambda: f'{IF.AB}',
    lambda: IF.A==1,
    lambda: IF.A<IF.B,
    lambda: int(IF.C),
    lambda: IF(-1),
    lambda: ~IF(0),
    lambda: (IF.A|IF.C).name,
    lambda: IF.A.value,
    lambda: IF.C in IF(9),
    lambda: hex(IF.C),
    lambda: ~IF.C,
    lambda: IF(-2),
    lambda: S.ONE,
    lambda: str(S.Two),
    lambda: S.ONE=='one',
    lambda: S('x'),
    lambda: S.T+'y',
    lambda: S.ONE.upper(),
    lambda: json.dumps(S.ONE),
    lambda: json.dumps({S.ONE:I.B}),
    lambda: json.dumps([I.A,I.B]),
    lambda: f'{S.ONE:>5}',
    lambda: isinstance(S.ONE,str),
    lambda: I.A,
    lambda: I.A+1,
    lambda: str(I.A),
    lambda: I.A<I.B,
    lambda: sorted([I.B,I.A]),
    lambda: I(5),
    lambda: I.A==1,
    lambda: [10,20,30][I.A],
    lambda: f'{I.B:03d}',
    lambda: '%d'%I.B,
    lambda: I.A.real,
    lambda: range(I.B),
    lambda: {1:'q'}[I.A],
    lambda: 5 in I,
    lambda: int(I.B),
    lambda: float(I.B),
    lambda: M.A,
    lambda: str(M.A),
    lambda: M.A=='a',
    lambda: M('b'),
    lambda: f'{M.A}',
    lambda: N.A+1,
    lambda: str(N.A),
    lambda: f'{N.A}',
    lambda: M.A+'z',
    lambda: list(Names),
    lambda: Miss('b'),
    lambda: Miss('c'),
    lambda: Miss(1),
    lambda: Planet.EARTH,
    lambda: Planet.EARTH.mass,
    lambda: round(Planet.MARS.d,3),
    lambda: Planet((0.6,3.3)),
    lambda: Co.A,
    lambda: Co(2).label,
    lambda: Co.A.label,
    lambda: list(Co),
    lambda: list(Und),
    lambda: list(Tup),
    lambda: Tup.B.value,
    lambda: list(Expr),
    lambda: ~Inv.A,
    lambda: list(Inv),
    lambda: Inv.NOTA,
    lambda: Fn.A.m(),
    lambda: Fn.s(),
    lambda: Fn.c(),
    lambda: str(Fn.A),
    lambda: Fn.A.s(),
    lambda: f'{Fn.A}',
    lambda: Enum('G','A B C'),
    lambda: list(Enum('G','A B C')),
    lambda: list(Enum('G',['A','B'],start=5)),
    lambda: list(Enum('G',{'A':1,'B':'x'})),
    lambda: list(Flag('G','A B C')),
    lambda: list(IntEnum('G','A B')),
    lambda: list(Enum(value='G',names='A,B')),
    lambda: Enum('G','A B',module='mm').__module__,
    lambda: list(StrEnum('G','A B')),
]: t(f)
def d1():
    @unique
    class Q(Enum): A=1; B=1
def d2():
    class Q(C): Z=5
def d3():
    class Q(Enum): A=1; A=2
def d4():
    class Q(StrEnum): A=5
def d5():
    class Q(Flag): A='x'
def d6():
    class Base(Enum):
        def hi(self): return 'hi '+self.name
    class Q(Base): A=1
    return Q.A.hi(), Q.A, list(Q)
def d7():
    class Q(Enum):
        A=1
        class In: pass
        f=lambda s: 1
    return list(Q)
def d8():
    class Q(IntEnum): A='5'
    return Q.A
def d9():
    class Q(Enum):
        A=1
        @property
        def value(self): return 'v'
    return Q.A.value, Q.A
def d10():
    class Q(Flag, boundary=enum.KEEP): A=1
    return Q(5)
def d11():
    class Q(Enum):
        A=object(); B=[1]; C=None; D=1.5; E=True; G=1
    return Q.B, Q([1]), Q.C, Q.D, Q.E, Q.G, Q(None)
def d12():
    class Q(Enum):
        A=1
        def __eq__(self,o): return True
        def __hash__(self): return 1
    return Q.A==5
def d13():
    class Q(Enum):
        _ignore_=['tmp']
        tmp=5; A=1
    return list(Q)
def d14():
    class Meta(enum.EnumMeta):
        def extra(cls): return [m.value for m in cls]
    class Q(Enum, metaclass=Meta): A=1; B=auto()
    return Q.A, Q.extra(), Q(2), Q['B']
class Log(dict):
    def __setitem__(self,k,v):
        if not k.startswith('__'): print('store',k)
        dict.__setitem__(self,k,v)
class PM(type):
    @classmethod
    def __prepare__(mcs,name,bases,**kw): print('prep',name,bases,kw); return Log(seed=7)
    def __new__(mcs,name,bases,ns,**kw): print(type(ns).__name__, sorted(k for k in ns if not k.startswith('__'))); return super().__new__(mcs,name,bases,ns)
class UsesPM(metaclass=PM, flag=1):
    a=8
    def f(self): return self.a
    b: int = 3
    del b
print(UsesPM().f(), UsesPM.seed, UsesPM.__annotations__, hasattr(UsesPM,'b'))
class Nm(Enum):
    name=1; value=2; z=3
print(Nm.name, Nm.value.value, Nm.z.name, Nm.name.name)
def d15():
    class Q(Enum):
        A=enum.member(5); B=enum.nonmember(6)
    return list(Q), Q.B
for d in (d1,d2,d3,d4,d5,d6,d7,d8,d9,d10,d11,d12,d13,d14,d15): t(d)
match C.RED:
    case C.BLUE: print('blue')
    case C.RED: print('red')
print(isinstance(C, enum.EnumMeta), enum.EnumType is enum.EnumMeta, [c.name for c in C if c is not C.RED], C.RED.__class__, C.__name__, C.__doc__)
