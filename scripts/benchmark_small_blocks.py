#!/usr/bin/env python3
"""Isolated native allocator experiment; never changes or ships the SDK allocator.
Android arm64 only. Run after App latency benchmarks, not concurrently with them.
"""
import argparse, json, os, pathlib, shlex, shutil, statistics, subprocess, time
from build_support import ROOT, OUT, temporary, latest_outputs, app_build_lock, check_format
from benchmark_mobile import default_android_device


def run(command, **kwargs):
    return subprocess.run(list(map(str,command)),check=True,**kwargs)



def validate_result(result, mode):
    expected={(case,capacity,threads) for case in ['allocate-zero','writer-commit','writer-rpc']
              for capacity in [256,512,1024,2048,4096] for threads in [1,4]}
    rows=result['results']
    if result['mode']!=mode or len(rows)!=len(expected) or {(r['case'],r['capacity'],r['threads']) for r in rows}!=expected:
        raise RuntimeError('Incomplete allocator matrix')
    for row in rows:
        if not 0<row['p50_us']<=row['p95_us']<=row['p99_us'] or row['batches']!=300*row['threads']:
            raise RuntimeError('Invalid allocator measurements')
        if mode=='system' and row['cache_hits']!=0:
            raise RuntimeError('Cache unexpectedly enabled in baseline')
        if mode!='system' and row['cache_hits']==0:
            raise RuntimeError('Experimental cache was never exercised')


def main():
    p=argparse.ArgumentParser();p.add_argument('--device',default=None);p.add_argument('--runs',type=int,default=3)
    args=p.parse_args()
    if args.runs<3:p.error('At least 3 independent starts per allocator are required')
    check_format('rust')
    sdk=pathlib.Path(os.environ.get('ANDROID_HOME',str(pathlib.Path.home()/'Library/Android/sdk')))
    ndk=pathlib.Path(os.environ.get('ANDROID_NDK_HOME',str(sdk/'ndk/27.3.13750724')))
    toolchain=ndk/'toolchains/llvm/prebuilt/darwin-x86_64/bin'
    adb=[sdk/'platform-tools/adb','-s',args.device or default_android_device()]
    if subprocess.check_output(adb+['shell','getprop','ro.product.cpu.abi'],text=True).strip()!='arm64-v8a':
        raise RuntimeError('Experiment requires an arm64 Android device')
    with temporary('small-block-cache') as tmp:
        source=ROOT/'tests/benchmarks/small_block_cache.rs'
        (tmp/'Cargo.toml').write_text(f'''[package]
name="small-block-cache"
version="0.0.0"
edition="2024"
[workspace]
[dependencies]
flex-runtime={{path={json.dumps(str(ROOT/'runtime'))}}}
serde_json="=1.0.157"
[[bin]]
name="small-block-cache"
path={json.dumps(str(source))}
[profile.release]
lto="fat"
opt-level="z"
codegen-units=1
debug=1
''')
        shutil.copy2(ROOT/'Cargo.lock',tmp/'Cargo.lock')
        env={**os.environ,'CARGO_TARGET_DIR':str(tmp/'target'),
             'CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER':str(toolchain/'aarch64-linux-android26-clang'),
             'RUSTFLAGS':'-C link-arg=-Wl,-z,max-page-size=16384'}
        run(['cargo','build','--offline','--release','--target','aarch64-linux-android','--manifest-path',tmp/'Cargo.toml'],env=env)
        binary=tmp/'target/aarch64-linux-android/release/small-block-cache'
        run([toolchain/'llvm-strip','--strip-unneeded',binary])
        # Building can overlap App measurement; device execution cannot.
        with app_build_lock():
            destination=f'/data/local/tmp/flex-small-block-cache-{os.getpid()}'
            rows=[]
            try:
                run(adb+['push',binary,destination]);run(adb+['shell','chmod','700',destination])
                for trial in range(args.runs):
                    modes=['system','shared','thread'];modes=modes[trial%3:]+modes[:trial%3]
                    for mode in modes:
                        time.sleep(1)
                        result=json.loads(subprocess.check_output(adb+['shell',shlex.join([destination,mode])],text=True,timeout=300))
                        validate_result(result,mode)
                        result['trial']=trial;rows.append(result)
                        print('SMALL_BLOCK_CACHE_PASS',trial+1,mode,flush=True)
            finally:run(adb+['shell','rm','-f',destination])
        summary=[]
        for row in rows[0]['results']:
            key={k:row[k] for k in ['case','capacity','threads']}
            result=dict(key)
            for mode in ['system','shared','thread']:
                matched=[r for start in rows if start['mode']==mode for r in start['results'] if all(r[k]==v for k,v in key.items())]
                assert len(matched)==args.runs
                result[mode]={k:statistics.median(r[k] for r in matched) for k in ['p50_us','p95_us','p99_us','cache_hits','system_allocations']}
            summary.append(result)
            print(key,'P50 us',*[f"{mode}={result[mode]['p50_us']:.3f}" for mode in ['system','shared','thread']],flush=True)
        report={'device':subprocess.check_output(adb+['shell','getprop','ro.product.model'],text=True).strip(),
                'architecture':'arm64','mode':'Native Rust Release LTO opt=z; Android System allocator',
                'aggregation':'median of independent-start batch quantiles; source wire pre-encoded; not a Dart end-to-end pool result',
                'runs':rows,'summary':summary}
        with latest_outputs(['benchmarks/android-small-block-cache']) as staged:
            (staged/'benchmarks/android-small-block-cache/result.json').write_text(json.dumps(report,indent=2)+'\n')
    print('Latest small-block experiment:',OUT/'benchmarks/android-small-block-cache/result.json',flush=True)


if __name__=='__main__':main()
