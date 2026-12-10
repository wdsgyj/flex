#!/usr/bin/env python3
"""Dart release AOT timing + Flutter profile AOT allocation observation (macOS).
No raw profiles or build intermediates are retained. stdout is the report.
"""
import argparse, json, os, re, selectors, subprocess, time, urllib.parse, urllib.request
from build_support import ROOT, OUT, app_build_lock, temporary, remove
from build_acceptance import APP, run
SCENARIOS=['loop','dart-map','ascii','unicode','prepared-ascii','prepared-unicode','indexed-ascii','indexed-unicode','locate-read','typed-list','string-view','string-convert','encode-control']

def timing():
    with temporary('data-benchmark') as tmp:
        binary=tmp/'bench'
        run(['dart','compile','exe','test/data_benchmark.dart','-o',binary],ROOT/'packages/dart')
        run([binary,OUT/'native/libflex_runtime.dylib'])

def allocations():
    with app_build_lock(), temporary('profile-aot') as derived:
        process=None
        try:
            run(['flutter','build','macos','--config-only','--profile','--dart-define=flex.benchmark=true'],APP)
            run(['pod','install'],APP/'macos')
            run(['xcodebuild','-quiet','-workspace',APP/'macos/Runner.xcworkspace','-scheme','Runner','-configuration','Profile','-destination','platform=macOS,arch=arm64','-derivedDataPath',derived,'ARCHS=arm64','ONLY_ACTIVE_ARCH=YES','ENABLE_DEBUG_DYLIB=NO','build'])
            app=derived/'Build/Products/Profile/flex_acceptance.app/Contents/MacOS/flex_acceptance'
            process=subprocess.Popen([str(app),'--vm-service-port=0','--enable-dart-profiling'],stdout=subprocess.PIPE,stderr=subprocess.STDOUT,env=dict(os.environ,NSUnbufferedIO='YES'))
            selector=selectors.DefaultSelector();selector.register(process.stdout,selectors.EVENT_READ)
            pending=b'';base=None;ready=False;deadline=time.monotonic()+90
            while time.monotonic()<deadline and not (base and ready):
                for key,_ in selector.select(.25):
                    chunk=os.read(key.fileobj.fileno(),65536)
                    if not chunk:raise RuntimeError('Profile App exited')
                    pending+=chunk
                    while b'\n' in pending:
                        line,pending=pending.split(b'\n',1);line=line.decode(errors='replace')
                        if 'FLEX_BENCHMARK_READY' in line:ready=True
                        if 'FLEX_' in line:print(line,flush=True)
                        match=re.search(r'http://127\.0\.0\.1:\d+/[^\s]*',line)
                        if match:base=match.group(0).rstrip('/')+'/'
            selector.close()
            if not (base and ready):raise RuntimeError('No profile service/benchmark')
            def rpc(method,**params):
                url=base+method+'?'+urllib.parse.urlencode({k:str(v).lower() if isinstance(v,bool) else v for k,v in params.items()})
                with urllib.request.urlopen(url,timeout=60) as response:result=json.load(response)
                if 'error' in result:raise RuntimeError(result['error'])
                return result['result']
            vm=rpc('getVM')
            isolate=next(i['id'] for i in vm['isolates'] if 'ext.flex.benchmark' in rpc('getIsolate',isolateId=i['id']).get('extensionRPCs',[]))
            def bench(s,n):return rpc('ext.flex.benchmark',isolateId=isolate,scenario=s,iterations=n)
            for s in SCENARIOS:bench(s,20000)
            rows={}
            for s in SCENARIOS:
                before=rpc('getAllocationProfile',isolateId=isolate,gc=True,reset=True)
                heap_before=rpc('getIsolate',isolateId=isolate).get('_heaps')
                result=bench(s,1000)
                profile=rpc('getAllocationProfile',isolateId=isolate)
                heap_after=rpc('getIsolate',isolateId=isolate).get('_heaps')
                if not heap_before or not heap_after:
                    raise RuntimeError('VM does not expose GC counters; allocation interval cannot be validated')
                counts_before={k:v['collections'] for k,v in heap_before.items()}
                counts_after={k:v['collections'] for k,v in heap_after.items()}
                if counts_before!=counts_after:raise RuntimeError(f'GC interrupted {s}; rerun the sample')
                old={m['class']['name']:m for m in before['members']}
                row={}
                for m in profile['members']:
                    name=m['class']['name']
                    if name in ['_Uint8List','_Node','FlexString','_OneByteString','_TwoByteString','_ByteDataView','_Uint8ArrayView','_Utf8Decoder']:
                        row[name]={k:m.get(k,0)-old.get(name,{}).get(k,0) for k in ['instancesAccumulated','accumulatedSize','instancesCurrent']}
                rows[s]={'allocations_delta':row,'checksum':result['checksum'],'gc_during_sample':False}
            for s in ['loop','dart-map','ascii','unicode','prepared-ascii','prepared-unicode','indexed-ascii','indexed-unicode','locate-read','typed-list']:
                for c in ['_Uint8List','_Uint8ArrayView','_Node','FlexString']:
                    assert rows[s]['allocations_delta'][c]['instancesAccumulated']==0,(s,c)
            assert rows['string-view']['allocations_delta']['FlexString']['instancesAccumulated']==1000
            assert rows['string-view']['allocations_delta']['_Node']['instancesAccumulated']==1000
            assert rows['string-convert']['allocations_delta']['_TwoByteString']['instancesAccumulated']==1000
            assert rows['encode-control']['allocations_delta']['_Uint8List']['instancesAccumulated']>=1000
            print(json.dumps({'mode':'Flutter profile AOT','runtime':vm['version'],'iterations':1000,'results':rows}),flush=True)
        finally:
            if process and process.poll() is None:
                process.terminate()
                try:process.wait(timeout=5)
                except subprocess.TimeoutExpired:process.kill();process.wait()
            remove(APP/'build');remove(APP/'.dart_tool/flutter_build')
            for name in ['FlutterInputs.xcfilelist','FlutterOutputs.xcfilelist']:
                p=APP/'macos/Flutter/ephemeral'/name
                if p.exists():p.write_text('')

def main():
    p=argparse.ArgumentParser();p.add_argument('mode',choices=['timing','allocations','all'],default='all',nargs='?');a=p.parse_args()
    if a.mode in ['timing','all']:timing()
    if a.mode in ['allocations','all']:allocations()
if __name__=='__main__':main()
