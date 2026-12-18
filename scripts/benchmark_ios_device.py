#!/usr/bin/env python3
"""Release/AOT iOS benchmark via an already authenticated SSH connection.
Build, install the two IPAs with TrollStore, then run; no credentials are stored.
"""
import argparse, json, math, plistlib, shlex, shutil, signal, statistics, subprocess, sys, time, zipfile
from pathlib import Path
from build_support import ROOT, OUT, app_build_lock, temporary, latest_outputs, remove, check_format
from build_acceptance import APP, run, prepare_apple_symbols, strip_apple_app
from benchmark_rpc import validate_capacity_results, flutter_version

BUNDLE = 'dev.flex.benchmark'
CONTROL_BUNDLE = 'dev.flex.devicecontrol'
OUTPUT = OUT/'benchmarks/ios-device'


def archive(app, destination):
    with zipfile.ZipFile(destination, 'w', zipfile.ZIP_DEFLATED) as ipa:
        for path in app.rglob('*'):
            if path.is_file():ipa.write(path, 'Payload/'+app.name+'/'+str(path.relative_to(app)))


def verify_binary(binary, dsym=None):
    def output(command):return subprocess.check_output(list(map(str,command)),text=True)
    if output(['lipo','-archs',binary]).strip()!='arm64':raise RuntimeError('Unexpected architecture: '+str(binary))
    if '__DWARF' in output(['otool','-l',binary]):raise RuntimeError('Unstripped DWARF: '+str(binary))
    locals=[line for line in output(['nm','-U',binary]).splitlines()
        if len(line.split())>=3 and line.split()[-2] in {'t','d','s','b'}]
    if locals:raise RuntimeError('Unstripped local symbols: '+str(binary))
    if dsym:
        if output(['dwarfdump','--uuid',binary]).split()[1]!=output(['dwarfdump','--uuid',dsym]).split()[1]:
            raise RuntimeError('Mismatched symbols: '+str(binary))
        dwarf=next((dsym/'Contents/Resources/DWARF').iterdir())
        sections=output(['otool','-l',dwarf])
        if '__debug_info' not in sections or '__debug_line' not in sections:
            raise RuntimeError('Missing debug sections: '+str(dsym))


def build():
    with app_build_lock(), temporary('ios-device') as tmp, latest_outputs(['benchmarks/ios-device']) as staging:
        target=staging/'benchmarks/ios-device'; native=target/'symbols/native';native.mkdir(parents=True)
        config=[APP/'ios/Flutter/Generated.xcconfig', APP/'ios/Flutter/flutter_export_environment.sh']
        saved={p:p.read_bytes() if p.exists() else None for p in config}
        try:
            check_format('dart', 'swift', 'rust')
            run(['flutter','pub','get','--enforce-lockfile'],APP)
            run(['flutter','analyze'],APP);run(['flutter','test'],APP)
            run(['flutter','build','ios','--config-only','--release','--no-codesign',
                '--dart-define=flex.rpcBenchmark=true','--dart-define=flex.rpcLocalOnly=true',
                '--dart-define=flex.deviceBenchmark=true'],APP)
            run(['pod','install'],APP/'ios')
            run(['xcodebuild','-quiet','-workspace',APP/'ios/Runner.xcworkspace','-scheme','Runner',
                '-configuration','Release','-sdk','iphoneos','-destination','generic/platform=iOS',
                '-derivedDataPath',tmp/'derived','ARCHS=arm64','ONLY_ACTIVE_ARCH=YES','CODE_SIGNING_ALLOWED=NO',
                'DEBUG_INFORMATION_FORMAT=dwarf-with-dsym','SWIFT_OPTIMIZATION_LEVEL=-Osize',
                'GCC_OPTIMIZATION_LEVEL=s','DEAD_CODE_STRIPPING=YES','TREE_SHAKE_ICONS=true',
                f'SPLIT_DEBUG_INFO={target/"symbols/dart"}','build'])
            products=tmp/'derived/Build/Products/Release-iphoneos'
            for dsym in products.glob('*.dSYM'):
                if prepare_apple_symbols(dsym):shutil.copytree(dsym,native/dsym.name)
            if not (native/'FlexRuntime.framework.dSYM').exists():
                shutil.copytree(OUT/'apple/FlexRuntime.xcframework/ios-arm64/dSYMs/FlexRuntime.framework.dSYM',native/'FlexRuntime.framework.dSYM')
            app=products/'Runner.app';strip_apple_app(app,False)
            info=app/'Info.plist';values=plistlib.loads(info.read_bytes())
            values.update(CFBundleIdentifier=BUNDLE,CFBundleDisplayName='Flex Benchmark',FlexRpcBenchmark=True)
            info.write_bytes(plistlib.dumps(values))
            for framework in app.glob('Frameworks/*.framework'):run(['codesign','--force','--sign','-',framework])
            # Ordinary app entitlements: platform/no-sandbox rights can prevent Metal initialization.
            run(['codesign','--force','--sign','-',app])
            verify_binary(app/'Runner',native/'Runner.app.dSYM')
            for framework in app.glob('Frameworks/*.framework'):
                dsym=native/(framework.name+'.dSYM')
                verify_binary(framework/framework.stem,dsym if dsym.exists() else None)
            if not list((target/'symbols/dart').glob('*.symbols')):raise RuntimeError('Missing Dart symbols')
            archive(app,target/'Runner.ipa')
            control=tmp/'Wake.app';control.mkdir()
            (control/'Info.plist').write_bytes(plistlib.dumps(dict(CFBundleIdentifier=CONTROL_BUNDLE,
                CFBundleExecutable='Wake',CFBundleName='Flex Device Control',CFBundlePackageType='APPL',
                CFBundleVersion='1',CFBundleShortVersionString='1.0',MinimumOSVersion='15.0',LSUIElement=True)))
            run(['xcrun','--sdk','iphoneos','clang','-target','arm64-apple-ios15.0','-Os','-g','-fobjc-arc','-c',
                ROOT/'tests/acceptance/native/IOSDeviceWake.m','-o',tmp/'Wake.o'])
            run(['xcrun','--sdk','iphoneos','clang','-target','arm64-apple-ios15.0','-g',
                '-framework','Foundation',tmp/'Wake.o','-o',control/'Wake'])
            run(['dsymutil',control/'Wake','-o',native/'Wake.dSYM']);run(['strip','-S','-x',control/'Wake'])
            ent=tmp/'wake.entitlements'
            ent.write_bytes(plistlib.dumps({key:True for key in ['platform-application',
                'com.apple.private.security.no-container','com.apple.private.security.no-sandbox',
                'com.apple.private.hid.client.event-dispatch','com.apple.springboard.launchapplications',
                'com.apple.springboard.opensensitiveurl','com.apple.managedconfiguration.profiled-access']}))
            run(['codesign','--force','--sign','-','--entitlements',ent,control])
            verify_binary(control/'Wake',native/'Wake.dSYM');archive(control,target/'Wake.ipa')
        finally:
            for path,data in saved.items():
                if data is None:remove(path)
                else:path.write_bytes(data)
            remove(APP/'build');remove(APP/'.dart_tool/flutter_build')
    print('IOS_DEVICE_BUILD_PASS',OUTPUT,flush=True)


def validate_result(result):
    if not result.get('checksum') or not result.get('local_only') or len(result.get('results',[]))!=323:
        raise RuntimeError('Incomplete iOS RPC matrix')
    payloads={r['payload'] for r in result.get('capacity_results',[])}
    expected={(route,p,construct,consume,1) for p in payloads
        for route in ['method','binary','ffi','build','codec']
        for construct in ([True,False] if route in ['binary','ffi'] else [True])
        for consume in ['read-n','materialize-all']}
    expected.add(('ffi','small',False,'read-n',4))
    keys=set()
    for row in result['results']:
        key=tuple(row[k] for k in ['route','payload','construction','consumption','concurrency'])
        if key in keys:raise RuntimeError('Duplicate iOS RPC case')
        keys.add(key)
        if any(not math.isfinite(row.get(k,0)) or row.get(k,0)<=0 for k in ['samples','p50_us','p95_us','p99_us']) or not row['p50_us']<=row['p95_us']<=row['p99_us']:
            raise RuntimeError('Invalid iOS RPC metrics')
    if keys!=expected:raise RuntimeError('Mismatched iOS RPC matrix')
    validate_capacity_results(result)


def summarize(runs):
    def metric(table, **match):
        selected=[]
        for result in runs:
            rows=[r for r in result[table] if all(r.get(k)==v for k,v in match.items())]
            if len(rows)!=1:raise RuntimeError(f'Incomplete summary pair: {match}')
            selected.append(rows[0])
        return {k:statistics.median(r[k] for r in selected) for k in ['p50_us','p95_us','p99_us']}
    payloads=list(dict.fromkeys(r['payload'] for r in runs[0]['capacity_results']))
    return dict(aggregation='median of per-start quantiles; microseconds; no pooled quantiles',rpc=[
        dict(payload=p,consumption=c,**{label:metric('results',payload=p,consumption=c,concurrency=1,
            route=route,construction=construct) for label,route,construct in
            [('method','method',True),('local_build','ffi',True),('local_reuse','ffi',False)]})
        for p in payloads for c in ['read-n','materialize-all']],capacity=[
        dict(payload=p,**{root+'_'+label:metric('capacity_results',payload=p,root=root,capacity_mode=mode)
            for root in ['map','list'] for label,mode in [('default','default-growth'),('reserved','preallocated')]})
        for p in payloads])


def capture(args):
    ssh=['ssh','-o','BatchMode=yes']
    if args.control_path:ssh+=['-S',args.control_path]
    ssh+=[args.host]
    def remote(command, check=True):
        return subprocess.run(ssh+[command],text=True,capture_output=True,check=check,timeout=120)
    def location(bundle, key):
        info=remote('uicache -i '+shlex.quote(bundle)).stdout
        return next(line.split(': ',1)[1] for line in info.splitlines() if line.startswith(key+': '))
    app=location(BUNDLE,'Path');container=location(BUNDLE,'Container Path')
    wake=shlex.quote(location(CONTROL_BUNDLE,'Path')+'/Wake');tmp=container+'/tmp'
    def stop():
        for line in remote('ps -axo pid,command').stdout.splitlines():
            parts=line.strip().split(None,1)
            if len(parts)==2 and parts[1].removeprefix('/private')==app.removeprefix('/private')+'/Runner':
                remote('kill -TERM '+str(int(parts[0])),False)
    rows=[];awake_pid=None
    original_lock=remote(wake+' lockconfig').stdout.strip()
    try:
        remote('rm -f '+shlex.quote(tmp+'/flex-awake.log'))
        awake_pid=int(remote('nohup '+wake+' holdawake > '+shlex.quote(tmp+'/flex-awake.log')+
            ' 2>&1 < /dev/null & echo $!').stdout.strip())
        for attempt in range(30):
            assertion=remote('cat '+shlex.quote(tmp+'/flex-awake.log'),False).stdout
            if 'IOS_AWAKE_ASSERTION code=0 ' in assertion:break
            if 'IOS_AWAKE_ASSERTION code=' in assertion:raise RuntimeError(assertion)
            time.sleep(.1)
        else:raise RuntimeError('Display sleep assertion did not start')
        for attempt in range(30):
            lock=remote(wake+' lockconfig').stdout.strip()
            if 'effective=2147483647' in lock:break
            time.sleep(.1)
        else:raise RuntimeError('Automatic locking could not be disabled: '+lock)
        for trial in range(args.runs):
            stop()
            remote('rm -f '+' '.join(shlex.quote(tmp+'/flex-rpc-benchmark.'+ext) for ext in ['json','json.tmp','log','error']))
            remote("printf '%s\\n' "+str(trial)+' > '+shlex.quote(tmp+'/flex-benchmark-trial'))
            remote(wake);remote(wake+' '+shlex.quote(BUNDLE))
            start=time.monotonic();last=''
            while time.monotonic()-start<1800:
                state=remote(wake+' keepawake',False)
                if state.returncode:raise RuntimeError('Device locked during benchmark; discard this run: '+state.stderr)
                log=remote('tail -1 '+shlex.quote(tmp+'/flex-rpc-benchmark.log'),False).stdout.strip()
                if log and log!=last:print(trial,log,flush=True);last=log
                failure=remote('cat '+shlex.quote(tmp+'/flex-rpc-benchmark.error'),False)
                if failure.returncode==0:raise RuntimeError(failure.stdout)
                result=remote('cat '+shlex.quote(tmp+'/flex-rpc-benchmark.json'),False)
                if result.returncode==0:
                    row=json.loads(result.stdout);validate_result(row)
                    row.update(trial=trial,launch_to_report_seconds=time.monotonic()-start)
                    rows.append(row);print('IOS_DEVICE_PASS',trial+1,flush=True);break
                time.sleep(3)
            else:raise TimeoutError('iOS benchmark timed out')
            stop();time.sleep(15)
    finally:
        try:stop()
        finally:
            if awake_pid:
                process=remote('ps -o command= -p '+str(awake_pid),False).stdout.strip()
                if process==shlex.split(wake)[0]+' holdawake':remote('kill -TERM '+str(awake_pid),False)
                for attempt in range(30):
                    restored_lock=remote(wake+' lockconfig').stdout.strip()
                    if restored_lock==original_lock:break
                    time.sleep(.1)
                else:raise RuntimeError('Automatic lock setting was not restored: '+restored_lock)
    version=plistlib.loads(subprocess.check_output(ssh+['cat /System/Library/CoreServices/SystemVersion.plist']))
    report=dict(environment=dict(device=remote('/var/jb/usr/sbin/sysctl -n hw.machine').stdout.strip(),
        os_version=version['ProductVersion'],architecture='arm64',mode='Flutter Release/AOT; Rust Release LTO; Swift Osize',
        flutter=flutter_version(),jailbroken=True,renderer='default Metal/Impeller',
        validate_data=False,runtime_budget_bytes=512<<20,runtime_session_bytes=128<<20,
        keepawake='Auto-lock temporarily set to Never by control helper and restored after capture; IOPM display assertion; lock checked every 3s; no simulated input during timing',original_auto_lock=original_lock),
        methodology='23 fixtures; 323 local RPC + 92 Map/List capacity rows/start; 30 warmups; 600/150/60 samples by size; rotated order. read-n includes getter; materialize-all includes complete Dart conversion. GC/handle fence outside timers. Default initialCapacity=256 vs max(256, measured wire bytes), initial allocation included. Shared benchmark runtime budget 512 MiB. No iOS cross-process route.',
        runs=rows,summary=summarize(rows))
    OUTPUT.mkdir(parents=True,exist_ok=True)
    staging=OUTPUT/'rpc.json.tmp';staging.write_text(json.dumps(report,indent=2)+'\n');staging.replace(OUTPUT/'rpc.json')
    print('IOS_DEVICE_BENCHMARK_PASS',OUTPUT/'rpc.json',flush=True)


def main():
    parser=argparse.ArgumentParser(description=__doc__);sub=parser.add_subparsers(dest='command',required=True)
    sub.add_parser('build');run_parser=sub.add_parser('run')
    run_parser.add_argument('--host',required=True);run_parser.add_argument('--control-path')
    run_parser.add_argument('--runs',type=int,default=3)
    args=parser.parse_args()
    if args.command=='build':build()
    elif args.runs<1:parser.error('--runs must be positive')
    else:capture(args)


if __name__=='__main__':
    signal.signal(signal.SIGTERM,lambda *_:sys.exit(143))
    main()
