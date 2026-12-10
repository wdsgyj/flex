#!/usr/bin/env python3
"""Same-fixture MethodChannel/BinaryChannel/FFI comparison on arm64 devices.
Latest JSON results survive; Android also retains its stripped APK and matching symbols.
Compiler intermediates, logs and temporary AVD are removed.
"""
import argparse, base64, contextlib, json, os, pathlib, re, selectors, shutil, statistics, subprocess, time
from build_support import ROOT, OUT, app_build_lock, temporary, latest_outputs, remove
from build_acceptance import APP, run
from android_emulator import emulator
from benchmark_rpc import flutter_version, validate_capacity_results
from benchmark_isolates import validate_isolate_results, isolate_summary, RPC_ROWS
from benchmark_validation import validate_validation_results, validation_summary

DEFINES=['--dart-define=flex.rpcBenchmark=true']
IOS_BUNDLE='dev.flex.flexAcceptance'
ANDROID_BUNDLE='dev.flex.flex_acceptance'


def default_android_device():
    sdk=pathlib.Path(os.environ.get('ANDROID_HOME',str(pathlib.Path.home()/'Library/Android/sdk')))
    devices=subprocess.check_output([sdk/'platform-tools/adb','devices'],text=True)
    physical=[row.split()[0] for row in devices.splitlines()[1:]
              if len(row.split())>=2 and row.split()[1]=='device' and not row.split()[0].startswith('emulator-')]
    if len(physical)>1:raise RuntimeError('Multiple Android devices connected; select one with --device SERIAL')
    return physical[0] if physical else 'booted'


def capture(command, launch=None, env=None, companion=None, load_report=None, expected_rows=323, validate=validate_capacity_results):
    started=time.monotonic();ready=None;chunks={};expected=None
    process=subprocess.Popen(list(map(str,command)),stdout=subprocess.PIPE,stderr=subprocess.STDOUT,env=env)
    poll=selectors.DefaultSelector();poll.register(process.stdout,selectors.EVENT_READ)
    processes=[process];pending={process.stdout:b''}
    def finish(result):
        if not result['checksum'] or len(result['results'])!=expected_rows:raise RuntimeError('Incomplete fixture matrix')
        validate(result)
        result.update(launch_to_ready_us=ready,launch_to_report_seconds=time.monotonic()-started)
        return result
    if companion:
        extra=subprocess.Popen(list(map(str,companion)),stdout=subprocess.PIPE,stderr=subprocess.STDOUT,env=env)
        processes.append(extra);poll.register(extra.stdout,selectors.EVENT_READ);pending[extra.stdout]=b''
    try:
        if launch:launch()
        deadline=time.monotonic()+1800
        while time.monotonic()<deadline:
            for key,_ in poll.select(.25):
                block=os.read(key.fileobj.fileno(),65536)
                if not block:
                    poll.unregister(key.fileobj)
                    if not poll.get_map():raise RuntimeError('All benchmark log streams exited')
                    continue
                pending[key.fileobj]+=block
                while b'\n' in pending[key.fileobj]:
                    line,pending[key.fileobj]=pending[key.fileobj].split(b'\n',1);line=line.decode(errors='replace')
                    if 'FLEX_BENCHMARK_FAIL' in line:raise RuntimeError(line)
                    if 'FLEX_RPC_BENCHMARK_READY' in line:
                        ready=(time.monotonic()-started)*1e6;print('BENCHMARK_READY',flush=True)
                    if 'FLEX_RPC_BENCHMARK_FILE' in line:
                        if load_report is None:raise RuntimeError('No result file transport configured')
                        return finish(load_report())
                    if 'FLEX_RPC_BENCHMARK_PROGRESS' in line:print(line[line.index('FLEX_RPC_BENCHMARK_PROGRESS'):],flush=True)
                    match=re.search(r'FLEX_RPC_BENCHMARK_CHUNK (\d+)/(\d+) (.*)',line)
                    if match:
                        index,count=int(match[1]),int(match[2])
                        if expected is not None and expected!=count:raise RuntimeError('Inconsistent chunk count')
                        expected=count
                        if index in chunks:raise RuntimeError('Duplicate benchmark chunk')
                        chunks[index]=match[3]
                    if 'FLEX_RPC_BENCHMARK_DONE' in line:
                        if expected is None or set(chunks)!=set(range(expected)):raise RuntimeError('Missing benchmark chunks')
                        result=json.loads(base64.b64decode(''.join(chunks[i] for i in range(expected)),validate=True))
                        return finish(result)
        raise TimeoutError('Mobile benchmark timed out')
    finally:
        poll.close()
        for process in reversed(processes):
            if process.poll() is None:process.terminate()
            try:process.wait(timeout=5)
            except subprocess.TimeoutExpired:process.kill();process.wait()
            process.stdout.close()


def ios_build(tmp,device,unassisted=False):
    run(['flutter','build','ios','--config-only','--simulator','--debug',*DEFINES,'--dart-define=flex.rpcLocalOnly=true','--dart-define=flex.rpcUnassisted='+str(unassisted).lower()],APP)
    run(['pod','install'],APP/'ios')
    run(['xcodebuild','-quiet','-workspace',APP/'ios/Runner.xcworkspace','-scheme','Runner',
        '-configuration','Debug','-sdk','iphonesimulator','-destination',f'platform=iOS Simulator,id={device}',
        '-derivedDataPath',tmp/'derived','ARCHS=arm64','ONLY_ACTIVE_ARCH=YES','CODE_SIGNING_ALLOWED=NO',
        'ENABLE_DEBUG_DYLIB=NO','SWIFT_OPTIMIZATION_LEVEL=-Osize','GCC_OPTIMIZATION_LEVEL=s',
        'DEBUG_INFORMATION_FORMAT=dwarf-with-dsym','build'])
    return tmp/'derived/Build/Products/Debug-iphonesimulator/Runner.app'


def ios_runs(tmp,args):
    devices=json.loads(subprocess.check_output(['xcrun','simctl','list','devices','available','-j']))['devices']
    candidates=[(runtime,d) for runtime,group in devices.items() for d in group
                if (d['state']=='Booted' if args.device=='booted' else d['udid']==args.device) and 'iPhone' in d['name']]
    if not candidates:raise RuntimeError('Boot an arm64 iPhone simulator first, or specify --device')
    runtime,device=candidates[0];serial=device['udid']
    app=ios_build(tmp,serial,args.unassisted);run(['xcrun','simctl','install',serial,app])
    metadata={'device':device['name'],'runtime':runtime,'architecture':'arm64',
        'mode':'Flutter Debug/JIT (simulator limitation); Rust Release LTO; Swift Osize',
        'gc_policy':'32 MiB disposable Dart heap pressure plus UIApplication memory warning before cases; checked native handle/capacity fence outside timers; no forced GC within case',
        'os_version':next(r['version'] for r in json.loads(subprocess.check_output(['xcrun','simctl','list','runtimes','-j']))['runtimes'] if r['identifier']==runtime)}
    rows=[]
    try:
        for trial in range(args.runs):
            env=dict(os.environ,SIMCTL_CHILD_FLEX_RPC_BENCHMARK='1',SIMCTL_CHILD_FLEX_BENCH_TRIAL=str(trial),SIMCTL_CHILD_NSUnbufferedIO='YES')
            row=capture(['xcrun','simctl','spawn',serial,'log','stream','--style','compact','--level','debug',
                '--predicate','(process == "Runner") AND (eventMessage CONTAINS "FLEX_")'],env=env,
                companion=['xcrun','simctl','launch','--console','--terminate-running-process',serial,IOS_BUNDLE])
            row['trial']=trial;rows.append(row);print('IOS_BENCHMARK_PASS',trial+1,flush=True)
            subprocess.run(['xcrun','simctl','terminate',serial,IOS_BUNDLE],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
    finally:
        subprocess.run(['xcrun','simctl','terminate',serial,IOS_BUNDLE],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        subprocess.run(['xcrun','simctl','uninstall',serial,IOS_BUNDLE],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
    return metadata,rows


def android_build(tmp,unassisted=False,isolates=False,validation=False):
    run(['python3','scripts/build_loader_probe.py'])
    run(['flutter','build','apk','--release','--target-platform','android-arm64','--tree-shake-icons',
         '--split-debug-info='+str(tmp/'symbols/dart'),*DEFINES,'--dart-define=flex.validationBenchmark='+str(validation).lower(),'--dart-define=flex.isolateBenchmark='+str(isolates).lower(),'--dart-define=flex.rpcLocalOnly=false','--dart-define=flex.rpcUnassisted='+str(unassisted).lower()],APP)
    # Gradle/R8 strips the installed APK; native/Dart symbols stay in this scope.
    return APP/'build/app/outputs/flutter-apk/app-release.apk'


@contextlib.contextmanager
def android_awake(adb):
    # MIUI can suspend the Flutter root isolate behind keyguard despite Activity
    # KEEP_SCREEN_ON. Restore the exact device setting even on a failed run.
    previous=subprocess.check_output(adb+['shell','settings','get','global','stay_on_while_plugged_in'],text=True).strip()
    try:
        run(adb+['shell','svc','power','stayon','true'])
        yield
    finally:
        command=['delete','global','stay_on_while_plugged_in'] if previous=='null' else ['put','global','stay_on_while_plugged_in',previous]
        run(adb+['shell','settings',*command])


def android_runs(tmp,args):
    apk=android_build(tmp,args.unassisted,args.isolates,args.validation)
    sdk=pathlib.Path(os.environ.get('ANDROID_HOME',str(pathlib.Path.home()/'Library/Android/sdk')))
    context=emulator() if args.device=='booted' else contextlib.nullcontext(args.device)
    rows=[]
    with context as device, contextlib.ExitStack() as cleanup:
        adb=[sdk/'platform-tools/adb','-s',device]
        cleanup.enter_context(android_awake(adb))
        def prop(name):return subprocess.check_output(adb+['shell','getprop',name],text=True).strip()
        if prop('ro.product.cpu.abi')!='arm64-v8a':raise RuntimeError('Only arm64 Android is supported')
        simulated=prop('ro.kernel.qemu')=='1'
        metadata={'device':prop('ro.product.model'),'api':prop('ro.build.version.sdk'),
            'os_version':prop('ro.build.version.release'),'architecture':'arm64',
            'device_kind':'emulator' if simulated else 'physical','soc':prop('ro.soc.model'),
            'mode':'Flutter Release/AOT; Rust Release LTO; Kotlin R8',
            'gc_policy':'32 MiB disposable Dart heap pressure, System.gc in host and remote process + Flutter notifyLowMemoryWarning between cases, outside timers; no forced GC within case'}
        if args.isolates or args.validation:metadata['gc_policy']='32 MiB disposable Dart heap pressure, System.gc in host + Flutter notifyLowMemoryWarning between cases, checked native handle/capacity fence outside timers; remote-process collection in validation mode only, no forced GC within a case'
        if simulated:metadata['emulator_version']=subprocess.check_output([sdk/'emulator/emulator','-version'],text=True).splitlines()[0]
        run(adb+['install','-r',apk])
        try:
            starts=[(trial,flag) for trial in range(args.runs)
                    for flag in ([False,True] if trial%2==0 else [True,False]) ] if args.validation else [(trial,False) for trial in range(args.runs)]
            for trial,flag in starts:
                run(adb+['shell','am','force-stop',ANDROID_BUNDLE])
                run(adb+['logcat','-c'])
                run(adb+['shell','input','keyevent','KEYCODE_WAKEUP'])
                row=capture(adb+['logcat','-v','raw','-s','FlexAcceptance:I','flutter:I'],
                    expected_rows=56 if args.validation else RPC_ROWS if args.isolates else 418,
                    validate=validate_validation_results if args.validation else validate_isolate_results if args.isolates else validate_capacity_results,
                    load_report=lambda:json.loads(subprocess.check_output(adb+['exec-out','cat',f'/sdcard/Android/data/{ANDROID_BUNDLE}/files/rpc-benchmark.json'],timeout=30)),
                    launch=lambda:run(adb+['shell','am','start','-n',ANDROID_BUNDLE+'/.MainActivity',
                        '--ez','flexBenchmark','true','--ei','flexTrial',str(trial),
                        '--ez','flexValidateData',str(flag).lower()]))
                if args.validation and row['validate_data']!=flag:raise RuntimeError('Host policy does not match requested policy')
                row['trial']=trial;rows.append(row);print('ANDROID_BENCHMARK_PASS',trial+1,'validation='+str(flag),flush=True)
        finally:
            subprocess.run(adb+['shell','am','force-stop',ANDROID_BUNDLE],stdout=subprocess.DEVNULL)
            subprocess.run(adb+['uninstall',ANDROID_BUNDLE],stdout=subprocess.DEVNULL)
    shutil.copy2(apk,tmp/'app-release.apk')
    shutil.copy2(APP/'build/app/outputs/mapping/release/mapping.txt',tmp/'symbols/mapping.txt')
    shutil.copytree(OUT/'symbols/android',tmp/'symbols/native')
    with temporary('check-benchmark-apk') as check:
        (check/'android').symlink_to(tmp,target_is_directory=True)
        run(['python3','-B','scripts/check_artifacts.py','android','--apps','--apps-root',check])
    return metadata,rows


def android_summary(report):
    """Compare matching operations; each reported quantile is the median across starts."""
    runs=report['runs']
    payloads=list(dict.fromkeys(row['payload'] for row in runs[0]['results']
                               if row['route']=='method' and row['consumption']=='read-n'))
    def metrics(table,**match):
        selected=[]
        for run in runs:
            rows=[row for row in run[table] if all(row.get(k)==v for k,v in match.items())]
            if len(rows)!=1:raise RuntimeError(f'Incomplete summary pair: {match}')
            selected.append(rows[0])
        return {name:statistics.median(row[name] for row in selected)
                for name in ['p50_us','p95_us','p99_us']}
    summary={'aggregation':'median of per-start quantiles, microseconds; not pooled quantiles',
             'rpc':[],'capacity':[]}
    for consumption in ['read-n','materialize-all']:
        print(f'ANDROID {consumption}: median P50 (us); build uses default capacity 256',flush=True)
        print('payload | MethodChannel | local build | remote build | local reuse | remote reuse',flush=True)
        for payload in payloads:
            row={'payload':payload,'consumption':consumption}
            for label,route,construction in [('method','method',True),('local_build','ffi',True),
                    ('remote_build','socket',True),('local_reuse','ffi',False),('remote_reuse','socket',False)]:
                row[label]=metrics('results',route=route,payload=payload,construction=construction,
                                   consumption=consumption,concurrency=1)
            summary['rpc'].append(row)
            print(payload+' | '+' | '.join(f"{row[key]['p50_us']:.1f}" for key in
                  ['method','local_build','remote_build','local_reuse','remote_reuse']),flush=True)
    print('ANDROID synchronous build P50 (us): default vs preallocated; allocation included',flush=True)
    print('payload | Map default | Map reserved | List default | List reserved',flush=True)
    for payload in payloads:
        row={'payload':payload}
        for root in ['map','list']:
            for label,mode in [('default','default-growth'),('reserved','preallocated')]:
                row[root+'_'+label]=metrics('capacity_results',payload=payload,root=root,capacity_mode=mode)
        summary['capacity'].append(row)
        print(payload+' | '+' | '.join(f"{row[key]['p50_us']:.1f}" for key in
              ['map_default','map_reserved','list_default','list_reserved']),flush=True)
    return summary


def main():
    p=argparse.ArgumentParser();p.add_argument('platform',choices=['ios','android']);p.add_argument('--runs',type=int,default=3)
    p.add_argument('--compare',action='store_true',help='Keep the immediately preceding same-platform measurement as baseline')
    p.add_argument('--device',help='iOS: booted simulator by default. Android: use the sole connected physical device, otherwise a temporary AVD; booted forces a temporary AVD')
    p.add_argument('--unassisted',action='store_true',help='Skip test GC/handle-count fence to reproduce automatic-reclamation pressure failures (512 MiB budget)')
    p.add_argument('--isolates',action='store_true',help='Android root/background isolate comparison; MethodChannel main/serial TaskQueue and default/preallocated/reused FlexMap')
    p.add_argument('--validation',action='store_true',help='Android same-APK paired all-source full wire validation on/off comparison')
    args=p.parse_args()
    if args.validation and (args.platform!='android' or args.isolates or args.compare or args.unassisted):p.error('--validation requires controlled Android runs without --isolates/--compare')
    if args.isolates and args.platform!='android':p.error('--isolates currently requires android')
    if args.isolates and args.compare:p.error('--isolates has its own same-start root/background reference')
    if not 1<=args.runs<=10:p.error('--runs must be 1..10')
    if args.device is None:args.device='booted' if args.platform=='ios' else default_android_device()
    config=[APP/'ios/Flutter/Generated.xcconfig',APP/'ios/Flutter/flutter_export_environment.sh']
    path=f'benchmarks/{args.platform}'+('-validation' if args.validation else '-isolates' if args.isolates else '')
    baseline=json.loads((OUT/path/'rpc.json').read_text()) if args.compare else None
    with app_build_lock(),temporary('mobile-benchmark') as tmp,latest_outputs([path]) as staged:
        saved={f:f.read_bytes() if f.exists() else None for f in config}
        try:
            run(['flutter','pub','get','--enforce-lockfile'],APP)
            run(['flutter','analyze'],APP);run(['flutter','test'],APP)
            metadata,rows=(ios_runs if args.platform=='ios' else android_runs)(tmp,args)
            if args.platform=='android' and not args.isolates and not args.validation:
                for row in rows:
                    topology=row['topology']
                    assert topology['caller_pid']==topology['native_pid'] and topology['remote_pid']!=topology['caller_pid']
                metadata['rpc_rows_per_start']=418
            else:metadata['rpc_rows_per_start']=56 if args.validation else RPC_ROWS if args.isolates else 323
            if args.unassisted:metadata['gc_policy']='Automatic collection only; no test GC requests or handle-count fence'
            report={'version':3,'platform':args.platform,'environment':metadata,'flutter':flutter_version(),
                'host':{'architecture':os.uname().machine,'cpu':subprocess.check_output(['sysctl','-n','machdep.cpu.brand_string'],text=True).strip()},
                'storage_budget_bytes':512 << 20,'between_case_collection':not args.unassisted,
                'collection_fence':None if args.unassisted else {'max_handles_exclusive':1024,'max_owner_capacity_bytes_exclusive':64 << 20,'outside_timers':True,'check_interval_ms':20,'max_checks':50},
                'methodology':'23 identical desktop fixtures; iOS local native echo, Android local plus authenticated remote process echo. 323 iOS / 418 Android RPC rows plus 92 capacity rows/start; Map/List default initialCapacity=256 vs max(256, measured wire bytes), synchronous build including initial allocation, wire/checksum equality outside timers. byte_growth_required derives from wire length; language collections/metadata may still grow. MethodChannel, BinaryChannel+Flex, FFI, Android socket (automatic Inline/Shared), build-only, StandardMessageCodec-only. All complete echoes checked before timing. read-n or materialize-all with checksum outside timer. Ordinary source values prepared; Flex constructed per call or reused. 30 warmups, 600/150/60 samples by wire size, rotated order per start; 20 ms idle between cases outside timing. Benchmark-only 512 MiB runtime budget (production default unchanged); Controlled mode uses 32 MiB disposable Dart heap pressure, requests native/VM GC and waits for fewer than 1024 live handles and 64 MiB owner capacity before cases, outside timers; --unassisted skips that fence. Unassisted stress can exhaust the 4096-handle cap or 128 MiB budget; these are controlled finite-burst latency results, not sustained-throughput acceptance. Identical async/await cadence. No quantile subtraction. Device identity and build mode must match for before/after speedup comparisons; iOS JIT vs Android AOT must not be compared as platform speed.',
                'runs':rows}
            if baseline:
                baseline.pop('baseline',None);report['baseline']=baseline
                report['baseline_same_device']=all(baseline['environment'].get(key)==metadata.get(key) for key in ['device','os_version','architecture','mode'])
                if not report['baseline_same_device']:print('Baseline uses a different device or mode; do not infer optimization speedup from it',flush=True)
            if args.validation:
                report['methodology']='Same Release APK, paired independent process starts with immutable data validation policy false/true in AB/BA order; effective process config checked. 23 fixtures x Map/List x default 256/preallocated wire size = 92 synchronous build rows/start, initial allocation included; 4 fixtures x MethodChannel/local FFI default/preallocated/reuse/remote default/preallocated/reuse x read-n/full materialization = 56 root-isolate RPC rows/start; caller/native/remote PID topology checked. Input generation, wire/checksum verification, warmup and collection fences outside timers; 600/150/60 samples by wire size, 30 warmups. Preallocation avoids byte-buffer growth only. Controls share cadence and APK. Publication, import and Inline/Shared receive share the same data validation policy. Per-start quantile medians, no quantile subtraction or claim of isolated validation duration.'
                report['summary']=validation_summary(report)
            elif args.isolates:
                report['methodology']='23 same fixtures x 2 isolates x 5 modes x 2 consumption modes = 460 rows/start. RootIsolateToken + BackgroundIsolateBinaryMessenger; samples timed entirely in caller isolate, final reports alone cross SendPort; startup/discovery/thread probes untimed. Same Kotlin inline echo through MethodChannel default platform task runner, MethodChannel default serial background TaskQueue, or local FFI caller thread. Both MethodChannels share the same Kotlin echo handler and StandardMethodCodec; serial TaskQueue does not promise a fixed OS thread. Includes read-n getter or complete materialization; full echo checks and byte-identical capacity validation outside timers. Flex modes default 256, preallocated max(256, wire bytes), reuse; initial allocation included when building. 30 warmups; 600/150/60 samples by wire size; rotated case order and alternating first isolate per start; 20ms idle and controlled collection fence outside samples. Sequential awaits in both routes. Native daemon attachment reused to OS thread exit; background isolate may migrate OS threads. Median per-start quantiles, no quantile subtraction; no claim of isolated thread-switch/JNI cost or sustained throughput.'
                report['summary']=isolate_summary(report)
            elif args.platform=='android':report['summary']=android_summary(report)
            if args.platform=='android':
                shutil.copy2(tmp/'app-release.apk',staged/path/'app-release.apk')
                shutil.copytree(tmp/'symbols',staged/path/'symbols')
            (staged/path/'rpc.json').write_text(json.dumps(report,indent=2)+'\n')
        finally:
            for file,content in saved.items():
                if content is None:remove(file)
                else:file.write_bytes(content)
            remove(APP/'build');remove(APP/'.dart_tool/flutter_build');remove(APP/'android/.gradle');remove(APP/'android/.kotlin')
            remove(APP/'android/app/src/main/assets/loader-probe.dex')
    print('Latest mobile results:',OUT/path/'rpc.json',flush=True)
if __name__=='__main__':main()
