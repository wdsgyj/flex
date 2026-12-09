#!/usr/bin/env python3
"""Real macOS arm64 Flutter channel/FFI/socket Release AOT comparison.
Latest machine-readable results only; compiler files and raw profiles are removed.
"""
import argparse, json, os, pathlib, re, selectors, shutil, subprocess, time, urllib.parse, urllib.request
from build_support import ROOT, OUT, app_build_lock, temporary, remove, latest_outputs
from build_acceptance import APP, run, build_remote_helper, strip_apple_app

def validate_capacity_results(result):
    rows=result.get('capacity_results',[])
    if len(rows)!=92:raise RuntimeError('Incomplete capacity matrix')
    indexed={}
    for row in rows:
        key=(row['payload'],row['root'],row['capacity_mode'])
        if key in indexed:raise RuntimeError('Duplicate capacity case')
        indexed[key]=row
        if row['root'] not in {'map','list'} or row['capacity_mode'] not in {'default-growth','preallocated'}:
            raise RuntimeError('Invalid capacity case')
        if not row.get('checksum') or any(row.get(k,0)<=0 for k in ['wire_bytes','samples','p50_us','p95_us','p99_us','ops_per_second']):
            raise RuntimeError('Invalid capacity metrics')
    payloads={r['payload'] for r in rows}
    if len(payloads)!=23:raise RuntimeError('Incomplete capacity payloads')
    for payload in payloads:
        for root in ['map','list']:
            default=indexed.get((payload,root,'default-growth'))
            reserved=indexed.get((payload,root,'preallocated'))
            if default is None or reserved is None:raise RuntimeError('Incomplete capacity pair')
            if default['initial_capacity_bytes']!=256 or default['wire_bytes']!=reserved['wire_bytes']:
                raise RuntimeError('Mismatched capacity pair')
            if reserved['initial_capacity_bytes']!=max(256,reserved['wire_bytes']) or reserved['byte_growth_required']:
                raise RuntimeError('Preallocated capacity insufficient')
            if default['byte_growth_required']!=(default['wire_bytes']>256):
                raise RuntimeError('Invalid default growth classification')

def capture(app, inline=False, profile=False, threshold=None, trial=0):
    env=dict(os.environ,NSUnbufferedIO='YES',FLEX_RPC_BENCHMARK='1',FLEX_BENCH_INLINE='1' if inline else '0',FLEX_BENCH_TRIAL=str(trial))
    if threshold is not None:env['FLEX_BENCH_THRESHOLD']=str(threshold)
    command=[app/'Contents/MacOS/flex_acceptance']
    if profile:
        # The macOS embedder reads engine switches from environment variables.
        env.update(FLUTTER_ENGINE_SWITCHES='2',FLUTTER_ENGINE_SWITCH_1='enable-dart-profiling=true',FLUTTER_ENGINE_SWITCH_2='vm-service-port=0')
    started=time.monotonic()
    p=subprocess.Popen(list(map(str,command)),stdout=subprocess.PIPE,stderr=subprocess.STDOUT,env=env)
    sel=selectors.DefaultSelector();sel.register(p.stdout,selectors.EVENT_READ)
    pending=b'';base=None;ready=False;launch_ready_us=None
    try:
        deadline=time.monotonic()+900
        while time.monotonic()<deadline:
            for key,_ in sel.select(.25):
                chunk=os.read(key.fileobj.fileno(),65536)
                if not chunk:raise RuntimeError(f'Benchmark exited {p.poll()}')
                pending+=chunk
                while b'\n' in pending:
                    line,pending=pending.split(b'\n',1);line=line.decode(errors='replace')
                    if 'FLEX_BENCHMARK_FAIL' in line:raise RuntimeError(line)
                    if 'FLEX_RPC_BENCHMARK_READY' in line:launch_ready_us=(time.monotonic()-started)*1e6
                    marker='FLEX_RPC_BENCHMARK_RESULT '
                    if marker in line:
                        result=json.loads(line.split(marker,1)[1]);validate_capacity_results(result);result['launch_to_report_seconds']=time.monotonic()-started;result['launch_to_ready_us']=launch_ready_us
                        return result
                    if 'FLEX_RPC_PROFILE_READY' in line:ready=True
                    match=re.search(r'http://127\.0\.0\.1:\d+/[^\s]*',line)
                    if match:base=match[0].rstrip('/')+'/'
            if profile and base and ready:
                return allocation_report(base)
        raise TimeoutError('Benchmark did not complete')
    finally:
        sel.close()
        p.terminate()
        try:p.wait(timeout=5)
        except subprocess.TimeoutExpired:p.kill();p.wait()
        # Private benchmark registry directories belong only to this App.
        directory=pathlib.Path.home()/'Library/Containers/dev.flex.flexAcceptance/Data/tmp'
        if directory.exists():
            for d in directory.glob('b??????'):remove(d)

def allocation_report(base):
    def rpc(method,**params):
        with urllib.request.urlopen(base+method+'?'+urllib.parse.urlencode(params),timeout=90) as r:body=json.load(r)
        if 'error' in body:raise RuntimeError(body['error'])
        return body['result']
    vm=rpc('getVM')
    isolate=next(i['id'] for i in vm['isolates'] if 'ext.flex.rpcBenchmark' in rpc('getIsolate',isolateId=i['id']).get('extensionRPCs',[]))
    def bench(route,payload,n,full=False):return rpc('ext.flex.rpcBenchmark',isolateId=isolate,route=route,payload=payload,construct='true',n=n,full=str(full).lower())
    cpu=[]
    # Select different costs: fixed overhead, many fields, nesting, large copy,
    # UTF-8 encoding, and complete result materialization. VM samples attribute
    # Dart stacks; native work may appear at its FFI caller, not inside Rust.
    for route,payload,full in [('build','small',False),('build','map4096',False),
        ('build','records256',False),('build','typed2048',False),('build','blob1024k',False),('build','unicode64k',False),
        ('ffi','map4096',True),('method','small',False)]:
        rpc('getAllocationProfile',isolateId=isolate,gc='true')
        warm=bench(route,payload,8,full)
        target=max(20,min(30000,int(800_000/max(1,warm['p50_us']))))
        chunk=max(1,min(256,(2<<20)//max(1,warm['wire_bytes'])))
        target=min(target,chunk*128)
        inclusive={};exclusive={};dart_names=set();count=0;operations=0;period=None
        # Bound each burst; native handles/budget have fixed admission limits.
        # Force collection only BETWEEN bursts, outside the sampled interval.
        while operations<target:
            rpc('getAllocationProfile',isolateId=isolate,gc='true')
            rpc('clearCpuSamples',isolateId=isolate)
            batch=min(chunk,target-operations)
            result=bench(route,payload,batch,full)
            samples=rpc('getCpuSamples',isolateId=isolate,timeOriginMicros=0,timeExtentMicros=9007199254740991)
            functions=samples.get('functions',[])
            def name(index):
                f=functions[index];fn=f.get('function',{})
                label=fn.get('name') or f.get('name') or f.get('resolvedUrl') or f.get('kind','unknown')
                if f.get('kind')=='Dart':
                    owner=fn.get('owner',{})
                    if owner.get('type')=='@Class':label=owner.get('name','')+'.'+label
                    dart_names.add(label)
                return label
            for sample in samples.get('samples',[]):
                stack=sample.get('stack',[])
                for label in {name(i) for i in stack}:inclusive[label]=inclusive.get(label,0)+1
                if stack:exclusive[name(stack[0])]=exclusive.get(name(stack[0]),0)+1
            operations+=batch;count+=samples.get('sampleCount',0);period=samples.get('samplePeriod')
        cpu.append({'route':route,'payload':payload,'consumption':result['consumption'],
            'operations':operations,'burst_operations':chunk,'sample_count':count,'sample_period_us':period,
            'top_dart_inclusive':sorted(((k,v) for k,v in inclusive.items() if k in dart_names),key=lambda x:-x[1])[:25],
            'top_dart_exclusive':sorted(((k,v) for k,v in exclusive.items() if k in dart_names),key=lambda x:-x[1])[:25],
            'top_inclusive':sorted(inclusive.items(),key=lambda x:-x[1])[:30],
            'top_exclusive':sorted(exclusive.items(),key=lambda x:-x[1])[:30]})
        print('CPU_PROFILE_PASS',route,payload,full,flush=True)
    rows=[]
    for route in ['method','binary','ffi','socket']:
        for payload in ['small','mixed','nested-small','map512','records256','blob256k','unicode64k']:
            bench(route,payload,30)
            n=100 if payload=='small' else 5
            for attempt in range(6):
                before=rpc('getAllocationProfile',isolateId=isolate,gc='true',reset='true')
                heaps_before=rpc('getIsolate',isolateId=isolate).get('_heaps',{})
                result=bench(route,payload,n)
                after=rpc('getAllocationProfile',isolateId=isolate)
                heaps_after=rpc('getIsolate',isolateId=isolate).get('_heaps',{})
                valid=bool(heaps_before) and {k:v['collections'] for k,v in heaps_before.items()}=={k:v['collections'] for k,v in heaps_after.items()}
                if valid:break
                n=max(1,n//2)
            old={m['class']['id']:m for m in before['members']}
            allocated=sum(m.get('instancesAccumulated',0)-old.get(m['class']['id'],{}).get('instancesAccumulated',0) for m in after['members'])
            size=sum(m.get('accumulatedSize',0)-old.get(m['class']['id'],{}).get('accumulatedSize',0) for m in after['members'])
            classes=[]
            for m in after['members']:
                count=m.get('instancesAccumulated',0)-old.get(m['class']['id'],{}).get('instancesAccumulated',0)
                delta=m.get('accumulatedSize',0)-old.get(m['class']['id'],{}).get('accumulatedSize',0)
                if count>0:classes.append({'class':m['class']['name'],'instances':count,'bytes':delta})
            rows.append({'route':route,'payload':payload,'operations':result['samples'],'allocation_totals_valid':valid,
                'instances_delta':allocated if valid else None,'bytes_delta':size if valid else None,
                'top_classes':sorted(classes,key=lambda x:-x['bytes'])[:15] if valid else None,
                'gc_before':heaps_before,'gc_after':heaps_after,'native_before':result['before'],'native_after':result['after']})
    symbolicate_cpu(cpu)
    return {'mode':'Flutter profile AOT (CPU/allocation observer, not release timing)','runtime':vm['version'],'cpu':cpu,'results':rows,
            'limitations':'CPU intervals use bounded bursts, forced GC between bursts, and a cap of 128 bursts; sample counts can be small. Inclusive counts overlap. Rust PCs use matching dSYM when available; deduplicated/outlined functions cannot be uniquely attributed, and nearest exported symbols are not exact attribution. Accumulated counters can undercount allocations reclaimed by GC. Native allocator occupancy is not malloc/ARC operation counts.'}

def symbolicate_cpu(rows, dwarf=None):
    labels={name for row in rows for field in ['top_inclusive','top_exclusive'] for name,_ in row[field]}
    offsets={name:match[1] for name in labels if (match:=re.search(r'FlexRuntime\+0x([0-9a-f]+)$',name))}
    mapped={}
    if offsets:
        dwarf=dwarf or OUT/'native/libflex_runtime.dylib.dSYM/Contents/Resources/DWARF/libflex_runtime.dylib'
        names=list(offsets)
        resolved=subprocess.check_output(['xcrun','atos','-arch','arm64','-o',str(dwarf),*[f'0x{offsets[n]}' for n in names]],text=True).splitlines()
        mapped={name:f'Rust[0x{offsets[name]}]: {symbol}' for name,symbol in zip(names,resolved)}
    for row in rows:
        for field in ['top_inclusive','top_exclusive']:
            for i,(name,count) in enumerate(row[field]):
                label=mapped.get(name,re.sub(r'\[Native\] .*/([^/]+\+0x[0-9a-f]+)$',r'[Native] \1',name))
                if name.startswith('flex_'):label='[Native nearest export] '+name
                row[field][i]=[label,count]

def flutter_version():
    raw=subprocess.check_output(['flutter','--version','--machine'],text=True)
    return json.loads(raw[raw.index('{'):])

def native_probes(tmp):
    binary=tmp/'build-profile'
    run(['dart','compile','exe','test/build_profile.dart','-o',binary],ROOT/'packages/dart')
    rows=[];native=[]
    for trial in range(3):
        command=[str(binary),str(OUT/'native/libflex_runtime.dylib')]+(['--sample'] if trial==0 else [])
        process=subprocess.Popen(command,stdout=subprocess.PIPE,text=True)
        try:
            for line in process.stdout:
                if line.startswith('NATIVE_PROFILE_READY'):
                    report=tmp/'native-sample.txt'
                    sample=subprocess.run(['sample',str(process.pid),'2','1','-file',str(report)],
                        stdout=subprocess.DEVNULL,stderr=subprocess.PIPE,text=True,timeout=15)
                    if sample.returncode==0:
                        content=report.read_text()
                        marker='Sort by top of stack'
                        native=content[content.find(marker):].split('Binary Images:')[0].strip().splitlines()[:30] if marker in content else content.splitlines()[:20]
                    else:native=['Native sampler unavailable: '+sample.stderr.strip()[:300]]
                elif line.startswith('{'):rows.append(json.loads(line))
            if process.wait(timeout=15)!=0:raise RuntimeError('ABI probe failed')
        finally:
            if process.poll() is None:process.kill();process.wait()
    return {'runs':rows,'native_top_of_stack':native,
        'limitations':'Standalone Dart AOT ABI probes. Field bytes/descriptors reused; handles returned synchronously, no Owner/finalizer. Live-buffer sweep controls unrelated retained buffers. Native sample is a separate sustained 3000-live-buffer interval; no raw trace retained.'}

def main():
    p=argparse.ArgumentParser();p.add_argument('--runs',type=int,default=3);p.add_argument('--profile',action='store_true')
    p.add_argument('--profile-only',action='store_true',help='Keep existing Release results and collect CPU/allocation/ABI probes only')
    p.add_argument('--storage-sweep',action='store_true',help='Also compare inline-only and shared-at-4k configurations')
    p.add_argument('--compare',action='store_true',help='Retain the immediately preceding measurement as this experiment baseline')
    a=p.parse_args()
    if a.profile_only:
        if a.compare:p.error('--profile-only cannot be combined with --compare')
        a.profile=True
    if not 1<=a.runs<=10:p.error('--runs must be 1..10')
    machine={'cpu':subprocess.check_output(['sysctl','-n','machdep.cpu.brand_string'],text=True).strip(),
        'memory_bytes':int(subprocess.check_output(['sysctl','-n','hw.memsize'])),
        'os':subprocess.check_output(['sw_vers','-productVersion'],text=True).strip(),
        'flutter':flutter_version(),
        'architecture':os.uname().machine}
    existing=json.loads((OUT/'benchmarks/rpc.json').read_text()) if a.profile_only else None
    baseline=json.loads((OUT/'benchmarks/rpc.json').read_text()) if a.compare else None
    if baseline is not None and baseline.get('version')!=3:p.error('comparison requires the expanded v3 fixtures')
    baseline_profile=json.loads((OUT/'benchmarks/allocations.json').read_text()) if a.compare and a.profile else None
    baseline_probes=json.loads((OUT/'benchmarks/build-profile.json').read_text()) if a.compare and a.profile else None
    with app_build_lock(),temporary('rpc-benchmark') as tmp,latest_outputs(['benchmarks']) as staged:
        # Mobile measurements are independent latest sets, not old macOS runs.
        for platform in ['ios','android']:
            source=OUT/'benchmarks'/platform
            if source.exists():shutil.copytree(source,staged/'benchmarks'/platform)
        results=[]
        try:
            for mode in (['profile'] if a.profile_only else ['release']+(['profile'] if a.profile else [])):
                run(['flutter','build','macos','--config-only','--'+mode,'--dart-define=flex.rpcBenchmark=true',
                    '--dart-define=flex.rpcProfile='+str(mode=='profile').lower()],APP)
                run(['pod','install'],APP/'macos')
                derived=tmp/mode
                run(['xcodebuild','-quiet','-workspace',APP/'macos/Runner.xcworkspace','-scheme','Runner','-configuration',mode.capitalize(),
                    '-destination','platform=macOS,arch=arm64','-derivedDataPath',derived,'ARCHS=arm64','ONLY_ACTIVE_ARCH=YES',
                    'ENABLE_DEBUG_DYLIB=NO','SWIFT_OPTIMIZATION_LEVEL=-Osize','GCC_OPTIMIZATION_LEVEL=s',
                    'DEAD_CODE_STRIPPING=YES',f'SPLIT_DEBUG_INFO={tmp}/dart-symbols','build'])
                app=derived/'Build/Products'/mode.capitalize()/'flex_acceptance.app'
                symbols=tmp/(mode+'-symbols');symbols.mkdir()
                build_remote_helper(app,symbols);strip_apple_app(app,True)
                if mode=='release':
                    configs=[(False,None,'auto-64k')]
                    if a.storage_sweep:configs += [(True,None,'inline-only'),(False,4096,'shared-at-4k')]
                    for inline,threshold,label in configs:
                        for trial in range(a.runs):
                            row=capture(app,inline,threshold=threshold,trial=trial);row.update(trial=trial,storage=label)
                            results.append(row)
                            print('BENCHMARK_PASS',row['storage'],trial+1,flush=True)
                else:
                    profile=capture(app,profile=True)
                    if baseline_profile:
                        baseline_profile.pop('baseline',None);profile['baseline']=baseline_profile
                    (staged/'benchmarks/allocations.json').write_text(json.dumps(profile,indent=2)+'\n')
            if a.profile:
                probes=native_probes(tmp)
                if baseline_probes:
                    baseline_probes.pop('baseline',None);probes['baseline']=baseline_probes
                (staged/'benchmarks/build-profile.json').write_text(json.dumps(probes,indent=2)+'\n')
            report={'version':3,'hardware':machine,'mode':'Flutter Release AOT + Rust Release LTO/strip + Swift Osize',
                'between_case_collection':True,'collection_fence':{'max_handles_exclusive':1024,'max_owner_capacity_bytes_exclusive':64<<20,'outside_timers':True,'dart_heap_pressure_bytes':32<<20},'methodology':'Controlled finite bursts with between-case 32 MiB heap pressure and checked resource fence; not sustained throughput. Previous baselines did not use this desktop fence. 23 payload shapes; precreated ordinary values. read-n vs materialize-all (all fields converted to ordinary Dart values). Full checksum outside timing, complete echo checks before timing. MethodChannel always encodes/decodes. Flex construction optional; build route omits RPC; codec route is Dart-only StandardMessageCodec encode+decode. Binary includes independent export/import both ends. Same async/await cadence for individual-call rows, 30 warmups; trial-rotated order; 600/150/60 samples by wire size. Additional 92 capacity rows cover both Map/List roots for all 23 payloads: default initialCapacity=256 vs max(256, measured wire bytes), same synchronous build with initial allocation included, full byte/checksum equality outside timers. Byte-growth classification derives from wire length; language collections/metadata may still grow. Data-only read microbenchmarks use batches of 20. No baseline subtraction. Native metrics cover App, not helper; VM profiles use separate Profile AOT builds with bounded bursts and GC outside CPU sampling intervals, not Release latency.',
                'runs':results}
            if existing:report=existing
            if baseline:
                baseline.pop('baseline',None);report['baseline']=baseline
            (staged/'benchmarks/rpc.json').write_text(json.dumps(report,indent=2)+'\n')
        finally:
            run(['flutter','build','macos','--config-only','--release'],APP)
            remove(APP/'build');remove(APP/'.dart_tool/flutter_build')
            for name in ['FlutterInputs.xcfilelist','FlutterOutputs.xcfilelist']:
                file=APP/'macos/Flutter/ephemeral'/name
                if file.exists():file.write_text('')
    print('Latest benchmark results:',OUT/'benchmarks',flush=True)
if __name__=='__main__':main()
