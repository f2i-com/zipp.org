# json: where a decoding error is, and the encoder's options.
import json, io
def t(f):
    try: print(repr(f()))
    except Exception as e: print(type(e).__name__, "|", e, getattr(e,'args',None))
for s in ['"a\nb"','"a\x00b"','["ok","a\tb"]','{"a\n":1}','"abc','"\\','"\\q"','"\\u12"','"\\u12G4"','"\\ud83d\\ude00"','"\\ud83d"','"\\ud83dx"','"\\ud83d\\u0041"','[1,]','{"a":1,}','{"a" 1}','{a:1}','[1 2]','','  ','nul','tru','01','1.','-','1e','-Infinity','NaN','[1','{"a"','{"a":','{','[','1 2',"{'a':1}",'\ufeff1','{"a":1,"a":2}','1e400','-0','-0.0','123456789012345678901234567890','1E5','[[]','"\x7f"','"é😀"',' \n\t [1 ,\r 2 ] ', '[1,\n2,\n x]','{"a":[1,2}','"a\\\nb"','{"a":1','[1,2','"\\u00e9"', '[1,,2]','{,}','{"a":}','\x0b1']:
    print(repr(s), end=' -> '); t(lambda: json.loads(s))
t(lambda: json.loads('"a\nb"',strict=False))
t(lambda: json.loads(b'[1]'))
t(lambda: json.loads(bytearray(b'[1]')))
t(lambda: json.loads('[1]'.encode('utf-16')))
t(lambda: json.loads(b'\xef\xbb\xbf[1]'))
t(lambda: json.loads(5))
t(lambda: json.loads(None))
t(lambda: json.load(io.StringIO('[1]')))
t(lambda: json.load(io.BytesIO(b'[1]')))
try: json.loads('[1,\n x]')
except json.JSONDecodeError as e: print(e.msg, repr(e.doc), e.pos, e.lineno, e.colno, e.args)
t(lambda: json.JSONDecodeError('m','a\nb',2))
t(lambda: str(json.JSONDecodeError('m','a\nb',2)))
for f in [
    lambda: json.dumps({1:2,None:3,True:4,1.5:5}),
    lambda: json.dumps({(1,2):3}),
    lambda: json.dumps({(1,2):3},skipkeys=True),
    lambda: json.dumps(float('nan')),
    lambda: json.dumps(float('inf'),allow_nan=False),
    lambda: json.dumps({1,2}),
    lambda: json.dumps(b'a'),
    lambda: json.dumps('é\u2028\x7f\x00"\\/'),
    lambda: json.dumps('é😀',ensure_ascii=False),
    lambda: json.dumps([1,[2,{'a':[]}],{}],indent=2),
    lambda: json.dumps([1,2],separators=(',',':')),
    lambda: json.dumps({'b':1,'a':2},sort_keys=True),
    lambda: json.dumps([],indent=2),
    lambda: json.dumps(1e16),
    lambda: json.dumps(1e-7),
    lambda: json.dumps((1,2)),
    lambda: json.dumps({'a':1},indent=0),
    lambda: json.dumps([1,2],indent=2,separators=(',',':')),
    lambda: json.dumps(object(),default=lambda o:'x'),
    lambda: json.dumps({'a':{1:2}},indent='--'),
]: t(f)
def circ():
    a=[]; a.append(a); return json.dumps(a)
t(circ)
class Enc(json.JSONEncoder):
    def default(self,o): return 'D'
t(lambda: json.dumps({1,2},cls=Enc))
t(lambda: json.JSONEncoder(indent=1).encode([1]))
t(lambda: json.JSONDecoder().decode('[1]'))
t(lambda: json.JSONDecoder().raw_decode('[1] x'))
