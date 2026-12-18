#!/usr/bin/env python3
"""Independent FlexBuffers cross-read/write; upstream exists only in a temp dir."""
import argparse, array, ctypes as C, hashlib, json, math, pathlib, random
import struct, sys, urllib.request, zipfile
from build_support import ROOT, temporary

UPSTREAM = {
    'name': 'flatbuffers', 'version': '25.12.19', 'license': 'Apache-2.0',
    'url': 'https://files.pythonhosted.org/packages/e8/2d/d2a548598be01649e2d46231d151a6c56d10b964d94043a335ae56ea2d92/flatbuffers-25.12.19-py2.py3-none-any.whl',
    'sha256': '7634f50c427838bb021c2d66a3d1168e9d199b0607e6329399f04846d42e20b4',
}
FIXTURES = ROOT/'tests/fixtures/data/wire'
KINDS = {'n':0,'b':1,'i':2,'f':3,'s':4,'x':5,'m':6,'l':7,'il':8,'fl':9}
U8P = C.POINTER(C.c_uint8)
class Reply(C.Structure):
    _fields_ = [("code", C.c_uint32), ("reserved", C.c_uint32), ("handle", C.c_uint64),
                ("data", U8P), ("length", C.c_uint64)]
class Select(C.Structure):
    _fields_ = [('key', U8P), ('key_length', C.c_uint64), ('index', C.c_uint64), ('mode', C.c_uint32), ('reserved', C.c_uint32)]
class Info(C.Structure):
    _fields_ = [('bytes', U8P), *[(n,C.c_uint64) for n in ['byte_length','owner','capacity','offset','length','keys_offset']], *[(n,C.c_uint32) for n in ['kind','width','key_width','reserved']]]
CALLBACK = C.CFUNCTYPE(C.c_uint32, C.c_uint64, C.c_uint64)
def key(k):
    b=k.encode('utf8'); ptr=C.cast(C.c_char_p(b),U8P)
    s=Select(ptr,len(b),0,1,0); s._keep=b
    return s
def at(i): return Select(None,0,i,2,0)
def check(code):
    assert code==0, f'Core ABI error {code}'
def equal(a,b):
    if isinstance(a,float):
        return (math.isnan(a) and math.isnan(b)) or (a==b and (a!=0 or math.copysign(1,a)==math.copysign(1,b)))
    if isinstance(a,list): return len(a)==len(b) and all(equal(x,y) for x,y in zip(a,b))
    return a==b

def cases():
    yield 'empty', ['m',[]], None
    yield 'nested', ['m',[
        ['name',['s','Alice\0你好😀']],['health',['i',100]],['empty',['n']],
        ['tags',['l',[['s','online'],['m',[['active',['b',True]]]],['l',[]],['m',[]]]]],
        ['blob',['x',[0,127,128,255]]],['negative',['f',-0.0]],['float',['f',1.5]],
    ]], None
    yield 'keys', ['m',[[k,['i',i]] for i,k in enumerate(['','a','aa','A','é','e\u0301','设置','😀','a😀'])]], None
    for width,lo,hi in [(1,-128,127),(2,-32768,32767),(4,-2147483648,2147483647),(8,-9223372036854775808,9223372036854775807)]:
        yield f'int-{width}', ['m',[['min',['i',lo]],['max',['i',hi]],['typed',['il',[lo,0,hi]]]]], {'width':width}
    for width in [4,8]:
        yield f'float-{width}', ['m',[['f',['f',-1.5]],['typed',['fl',[-0.0,1.5,-3.25]]]]], {'width':width}
    yield 'typed-empty', ['m',[['ints',['il',[]]],['floats',['fl',[]]]]], None
    for size in [2,3,4]:
        yield f'fixed-{size}', ['m',[['ints',['il',list(range(-size,0))]],['floats',['fl',[i+0.5 for i in range(size)]]]]], {'fixed':True}
    for width in [1,2,4,8]:
        yield f'indirect-{width}', ['m',[['int',['i',-42]],['float',['f',2.5]]]], {'indirect':True,'width':width}
    yield 'offset-2', ['m', [['head',['s','x'*260]],['tail',['m',[['key',['s','last']]]]]]], None
    # Unsupported but legal upstream encodings must never silently narrow.
    for t in ['uint','indirect-uint','uint-list','bool-list','key','key-list','string-list','fixed-uint']:
        yield 'unsupported-'+t, None, {'unsupported':t}

def builder_cases():
    """Expected values independently assembled from the shared builder corpus.

    Compare values and types, not bytes: legal width/pooling choices may differ.
    The second snapshot variant exercises ordinary vs typed Dart source arrays.
    """
    spec=json.loads((FIXTURES.parent/'builders.json').read_text())
    yield 'root-list',['l',[
        ['s','head'],['l',[]],['m',[]],['il',[-128,32768]],['fl',[]],
        ['x',[0,255]],['m',[['name',['s','tail']]]],['s','尾'],
    ]]
    keys=spec['keys'];ordered=sorted(range(len(keys)),key=lambda i:keys[i].encode('utf8'))
    for order,indices in enumerate([ordered,ordered[::-1],list(range(0,len(keys),2))+list(range(1,len(keys),2))]):
        yield f'keys-{order}',['m',[[keys[i],['i',i]] for i in indices]]
    for n in spec['payload_lengths']:
        yield f'growth-{n}',['m',[
            ['head',['m',[['name',['s','先\0é😀']]]]],
            ['payload',['x',[(i*37+11)&255 for i in range(n)]]],
            ['text',['s','é😀'*(n//6)+'x'*(n%6)]],
            ['tail',['m',[['name',['b',True]],['',['s','尾']]]]],
        ]]
    for n in spec['list_lengths']:
        yield f'list-{n}',['m',[
            ['list',['l',[['i',i-128] for i in range(n)]]],
            ['ints',['il',[i-128 for i in range(n)]]],
            ['floats',['fl',[i+0.5 for i in range(n)]]],
        ]]
    integers=list(map(int,spec['integers']))
    doubles=[struct.unpack('>d',bytes.fromhex(bits))[0] for bits in spec['float_bits']]
    yield 'numeric',['m',[
        *[[f'i{i}',['m',[['v',['i',v]]]]] for i,v in enumerate(integers)],
        *[[f'f{i}',['m',[['v',['f',v]]]]] for i,v in enumerate(doubles)],
        ['ints',['il',integers]],['floats',['fl',doubles]],
    ]]
    yield 'records',['m',[['records',['l',[
        ['m',[['id',['i',i]],['name',['s','设置😀']],['é',['i',i]],['e\u0301',['i',-i-1]]]]
        for i in range(spec['record_count'])
    ]]]]]
    yield 'snapshot-wide',['m',[['ints',['il',[-2**63,2**63-1]]],['floats',['fl',[1e100,-1e100]]]]]
    for variant in [0,1]:
        yield f'snapshot-{variant}',['m',[
            ['bytes',['x',[0,255]]],['ints',['il',[-128,32768]]],['floats',['fl',[-0.0,1.5]]],
            ['nested',['l',[['x',[0,7]],['il',[7,32768]],['fl',[7.0,1.5]]]]],
        ]]

    for i,model in enumerate(spec['random_models']):yield f'random-{i}',model

def read_binding_outputs(fb, directory):
    models=dict(builder_cases())
    files={p.stem:p for p in directory.glob('*.flex')}
    required=set(models)-{'snapshot-1'}
    assert required <= set(files) <= set(models), (directory,'missing',required-set(files),'unknown',set(files)-set(models))
    for name,path in sorted(files.items()):
        try: read_upstream(fb,path.read_bytes(),models[name])
        except Exception as e: raise AssertionError(f'{directory.name}/{name}') from e
    print(f'{directory.name}: {len(files)} binding-built buffers independently read by upstream')

def encode_upstream(fb, model, options=None):
    options=options or {}; b=fb.Builder(share_strings=True,share_keys=True)
    def emit(v):
        t=v[0]; x=v[1] if len(v)>1 else None
        if t=='m':
            with b.Map():
                for k,c in x: b.Key(k.encode('utf8'));emit(c)
        elif t=='l':
            with b.Vector():
                for c in x: emit(c)
        elif t=='n': b.Null()
        elif t=='b': b.Bool(x)
        elif t in ['i','f']:
            name=('Indirect' if options.get('indirect') else '')+('Int' if t=='i' else 'Float')
            width=options.get('width',0)
            if t=='f' and width: width=max(width,4)
            if t=='f' and abs(x)>3.4028234663852886e38: width=8
            getattr(b,name)(x,byte_width=width)
        elif t=='s': b.String(x)
        elif t=='x': b.Blob(bytes(x))
        elif t in ['il','fl']:
            width=options.get('width',8)
            if options.get('fixed'):
                b.FixedTypedVectorFromElements(x,element_type=fb.Type.INT if t=='il' else fb.Type.FLOAT)
            else:
                code={1:'b',2:'h',4:'i',8:'q'}[width] if t=='il' else ('f' if width==4 else 'd')
                b.TypedVectorFromElements(array.array(code,x))
        else: raise AssertionError(t)
    if options.get('unsupported'):
        with b.Map():
            b.Key(b'bad'); t=options['unsupported']
            if t=='uint': b.UInt(2**64-1)
            elif t=='indirect-uint': b.IndirectUInt(2**64-1)
            elif t=='uint-list': b.TypedVectorFromElements(array.array('Q',[0,2**64-1]))
            elif t=='fixed-uint': b.FixedTypedVectorFromElements([1,2],element_type=fb.Type.UINT)
            elif t=='key': b.Key(b'value')
            else:
                with b.TypedVector():
                    for x in [False,True] if t=='bool-list' else ['a','b']:
                        if t=='bool-list': b.Bool(x)
                        elif t=='key-list': b.Key(x.encode())
                        elif t=='string-list': b.String(x)
    else: emit(model)
    return bytes(b.Finish())

def read_upstream(fb, wire, model):
    def read(ref,m):
        t=m[0]
        if t=='m':
            value=ref.AsMap; entries=m[1]; assert len(value)==len(entries)
            actual={bytes(value.Keys[i].AsKeyBytes).decode('utf8'):value.Values[i] for i in range(len(value))}
            assert list(actual)==sorted(actual, key=lambda k:k.encode('utf8'))
            for k,v in entries: read(actual[k],v)
        elif t in ['l','il','fl']:
            value=ref.AsVector if t=='l' else ref.AsTypedVector
            assert len(value)==len(m[1])
            for i,c in enumerate(m[1]): read(value[i],c if t=='l' else ['i' if t=='il' else 'f',c])
        elif t=='n': assert ref.IsNull
        else:
            actual={'i':lambda:ref.AsInt,'f':lambda:ref.AsFloat,'b':lambda:ref.AsBool,
                's':lambda:ref.AsString,'x':lambda:list(ref.AsBlob)}[t]()
            assert equal(actual,m[1]), (t,actual,m[1])
    read(fb.GetRoot(wire), model)

class Core:
    def __init__(self,path):
        self.lib=C.CDLL(str(path)); self.callbacks=[]
        specs={
            'flex_runtime_info':[U8P],
            'flex_data_import':[C.c_uint32,U8P,U8P,C.c_uint64,C.c_void_p,C.c_uint32,C.POINTER(C.c_uint64)],
            'flex_data_build':[C.c_uint32,U8P,C.c_uint32,C.c_void_p,CALLBACK,C.c_uint64,C.POINTER(C.c_uint64)],
            'flex_data_release':[C.c_uint64],
            'flex_data_info':[C.c_uint64,C.POINTER(Info)],
            'flex_data_type':[C.c_uint64,C.POINTER(Select),C.POINTER(C.c_uint32)],
            'flex_data_child':[C.c_uint64,C.POINTER(Select),C.c_uint32,C.POINTER(C.c_uint64)],
            'flex_data_key':[C.c_uint64,C.c_uint64,C.POINTER(C.c_uint64)],
        }
        for name,typ in [('int64',C.c_int64),('float64',C.c_double),('bool',C.c_uint32)]:
            specs[f'flex_data_{name}']=[C.c_uint64,C.POINTER(Select),C.POINTER(typ)]
            specs[f'flex_builder_{name}']=[C.c_uint64,C.POINTER(Select),typ]
        specs['flex_builder_null']=[C.c_uint64,C.POINTER(Select)]
        for name in ['string','bytes']:
            specs[f'flex_builder_{name}']=[C.c_uint64,C.POINTER(Select),U8P,C.c_uint64]
        for name,typ in [('int64',C.c_int64),('float64',C.c_double)]:
            specs[f'flex_builder_{name}_list']=[C.c_uint64,C.POINTER(Select),C.POINTER(typ),C.c_uint64]
        specs['flex_builder_container']=[C.c_uint64,C.POINTER(Select),C.c_uint32,CALLBACK,C.c_uint64]
        for name,args in specs.items():
            f=getattr(self.lib,name);f.argtypes=args;f.restype=C.c_uint32
        self.id=(C.c_uint8*16)();check(self.lib.flex_runtime_info(self.id))
        # This corpus tests validation failures, so opt in explicitly. Production
        # default-off admission is exercised by the runtime policy tests.
        self.lib.flex_command.argtypes=[U8P,C.c_uint32,C.c_uint64,C.c_void_p,C.c_uint64,C.POINTER(Reply)]
        self.lib.flex_reply_release.argtypes=[C.POINTER(Reply)]
        payload=b'{"resources":{"data":{"validate_data":true}}}'
        reply=Reply()
        try:check(self.lib.flex_command(self.id,1,0,payload,len(payload),C.byref(reply)))
        finally:self.lib.flex_reply_release(C.byref(reply))
    def import_wire(self,wire,expected=0,kind=6):
        b=(C.c_uint8*len(wire)).from_buffer_copy(wire); h=C.c_uint64(999)
        code=self.lib.flex_data_import(1,self.id,b,len(wire),None,kind,C.byref(h))
        assert code==expected,(code,expected)
        if expected: assert h.value==0
        return h.value
    def info(self,h):
        info=Info();check(self.lib.flex_data_info(h,C.byref(info)));return info
    def read(self,h,model):
        t=model[0];info=self.info(h); assert info.kind==KINDS[t]
        entries=model[1];assert info.length==len(entries)
        def get(h,s,m):
            typ=C.c_uint32();check(self.lib.flex_data_type(h,C.byref(s),C.byref(typ)))
            assert typ.value==KINDS[m[0]], (typ.value,m)
            t=m[0]
            if t=='n': return
            if t in ['i','f','b']:
                n={'i':C.c_int64,'f':C.c_double,'b':C.c_uint32}[t]()
                check(getattr(self.lib,'flex_data_'+{'i':'int64','f':'float64','b':'bool'}[t]+'')(h,C.byref(s),C.byref(n)))
                assert equal(n.value,m[1]), (n.value,m)
            else:
                child=C.c_uint64();check(self.lib.flex_data_child(h,C.byref(s),KINDS[t],C.byref(child)))
                try:
                    if t in ['m','l','il','fl']: self.read(child.value,m)
                    else:
                        i=self.info(child.value);b=C.string_at(C.addressof(i.bytes.contents)+i.offset,i.length)
                        assert (b.decode('utf8') if t=='s' else list(b))==m[1]
                finally:check(self.lib.flex_data_release(child.value))
        if t=='m':
            for k,m in entries:get(h,key(k),m)
            sorted_keys=sorted([k for k,m in entries],key=lambda k:k.encode('utf8'))
            for index,k in enumerate(sorted_keys):
                ch=C.c_uint64();check(self.lib.flex_data_key(h,index,C.byref(ch)))
                try:
                    i=self.info(ch.value);assert C.string_at(C.addressof(i.bytes.contents)+i.offset,i.length).decode('utf8')==k
                finally:check(self.lib.flex_data_release(ch.value))
        else:
            for index,m in enumerate(entries):get(h,at(index),m if t=='l' else ['i' if t=='il' else 'f',m])
    def build(self,model):
        errors=[];callbacks=[]
        def cb(m):
            @CALLBACK
            def run(token,user):
                try:
                    for k,v in m[1] if m[0]=='m' else [(None,v) for v in m[1]]:
                        s=key(k) if k is not None else Select(); t=v[0];x=v[1] if len(v)>1 else None
                        if t in ['m','l']:
                            check(self.lib.flex_builder_container(token,C.byref(s),KINDS[t],cb(v),0))
                        elif t=='n':check(self.lib.flex_builder_null(token,C.byref(s)))
                        elif t in ['i','f','b']:
                            check(getattr(self.lib,'flex_builder_'+{'i':'int64','f':'float64','b':'bool'}[t]+'')(token,C.byref(s),x))
                        elif t in ['il','fl']:
                            a=((C.c_int64 if t=='il' else C.c_double)*len(x))(*x)
                            check(getattr(self.lib,'flex_builder_'+('int64' if t=='il' else 'float64')+'_list')(token,C.byref(s),a,len(x)))
                        else:
                            b=x.encode('utf8') if t=='s' else bytes(x);a=(C.c_uint8*len(b)).from_buffer_copy(b)
                            check(getattr(self.lib,'flex_builder_'+('string' if t=='s' else 'bytes')+'')(token,C.byref(s),a,len(b)))
                    return 0
                except BaseException as e:errors.append(e);return 29
            callbacks.append(run);return run
        h=C.c_uint64();code=self.lib.flex_data_build(1,self.id,KINDS[model[0]],None,cb(model),0,C.byref(h))
        if errors:raise errors[0]
        check(code);return h.value
    def wire(self,h):
        info=self.info(h);return C.string_at(info.bytes,info.byte_length)

def random_model(rng,depth=0):
    t=rng.choice(['n','b','i','f','s','x','il','fl']+(['m','l'] if depth<3 else []))
    if t=='n':return [t]
    if t=='b':x=rng.choice([True,False])
    elif t=='i':x=rng.choice([-2**63,2**63-1,rng.randrange(-100000,100000)])
    elif t=='f':x=rng.choice([-0.0,1.5,rng.uniform(-1e100,1e100)])
    elif t=='s':x=''.join(rng.choice('Aé\0😀设置') for _ in range(rng.randrange(25)))
    elif t=='x':x=[rng.randrange(256) for _ in range(rng.randrange(30))]
    elif t=='il':x=[rng.randrange(-2**63,2**63) for _ in range(rng.randrange(12))]
    elif t=='fl':x=[rng.uniform(-1e30,1e30) for _ in range(rng.randrange(12))]
    elif t=='m':x=[[f'{i}'+rng.choice(['','é','😀','设置']),random_model(rng,depth+1)] for i in range(rng.randrange(8))]
    else:x=[random_model(rng,depth+1) for _ in range(rng.randrange(8))]
    return [t,x]

def main():
    p=argparse.ArgumentParser();p.add_argument('library',nargs='?');p.add_argument('--write-fixtures',action='store_true')
    p.add_argument('--binding-output',type=pathlib.Path,action='append',default=[]);a=p.parse_args()
    core=Core(pathlib.Path(a.library).resolve()) if a.library else None
    with temporary('upstream-interop') as tmp:
        wheel=tmp/'upstream.whl'
        with urllib.request.urlopen(UPSTREAM['url'],timeout=60) as response: wheel.write_bytes(response.read())
        assert hashlib.sha256(wheel.read_bytes()).hexdigest()==UPSTREAM['sha256']
        with zipfile.ZipFile(wheel) as z:z.extractall(tmp/'python')
        sys.path.insert(0,str(tmp/'python'))
        from flatbuffers import flexbuffers as fb
        manifest={'producer':UPSTREAM,'cases':[]}
        for name,model,options in cases():
            wire=encode_upstream(fb,model,options);filename=name+'.flex'
            entry={'file':filename,'sha256':hashlib.sha256(wire).hexdigest()}
            if model is None:entry['error']=21
            else:entry['value']=model
            manifest['cases'].append(entry)
            if a.write_fixtures:FIXTURES.mkdir(parents=True,exist_ok=True);(FIXTURES/filename).write_bytes(wire)
            else:assert (FIXTURES/filename).read_bytes()==wire, filename+' changed'
            if core:
                h=core.import_wire(wire,0 if model else 21)
                if model:
                    try:core.read(h,model)
                    finally:check(core.lib.flex_data_release(h))
                    h=core.build(model)
                    try:read_upstream(fb,core.wire(h),model);core.read(h,model)
                    finally:check(core.lib.flex_data_release(h))
        manifest_text=json.dumps(manifest,ensure_ascii=False,indent=2)+'\n'
        if a.write_fixtures:(FIXTURES/'cases.json').write_text(manifest_text)
        else:assert (FIXTURES/'cases.json').read_text()==manifest_text
        for directory in a.binding_output:read_binding_outputs(fb,directory)
        if core:
            builder_count=0
            for name,model in builder_cases():
                h=core.import_wire(encode_upstream(fb,model),kind=KINDS[model[0]])
                try:core.read(h,model)
                except Exception as e:raise AssertionError('upstream builder case '+name) from e
                finally:check(core.lib.flex_data_release(h))
                h=core.build(model)
                try:read_upstream(fb,core.wire(h),model);core.read(h,model)
                except Exception as e:raise AssertionError('Core builder case '+name) from e
                finally:check(core.lib.flex_data_release(h))
                builder_count+=1
            # Cross the 16-bit offset boundary without retaining huge fixtures.
            large=['m', [['large',['s','x'*70000]],['tail',['m',[['s',['s','设置😀']]]]]]]
            h=core.import_wire(encode_upstream(fb,large))
            try:core.read(h,large)
            finally:check(core.lib.flex_data_release(h))
            h=core.build(large)
            try:read_upstream(fb,core.wire(h),large);core.read(h,large)
            finally:check(core.lib.flex_data_release(h))
            rng=random.Random(0x20261208)
            for _ in range(300):
                model=['m',[[f'k{i}',random_model(rng)] for i in range(rng.randrange(12))]]
                h=core.import_wire(encode_upstream(fb,model))
                try:core.read(h,model)
                finally:check(core.lib.flex_data_release(h))
                h=core.build(model)
                try:read_upstream(fb,core.wire(h),model);core.read(h,model)
                finally:check(core.lib.flex_data_release(h))
        print(f'FlexBuffers 25.12.19: {len(manifest["cases"])} fixed fixtures'+(f', {builder_count} builder cases, 300 randomized bidirectional ABI exchanges passed' if core else ' generated/verified'))
if __name__=='__main__':main()
