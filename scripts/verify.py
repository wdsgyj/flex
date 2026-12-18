#!/usr/bin/env python3
"""Core/platform acceptance; temporary compiler output is always removed."""
import argparse, os, subprocess, sys, pathlib
from build_support import ROOT, OUT, temporary, remove, check_format
ENV={**os.environ,'PUB_HOSTED_URL':'https://pub.dev'}
def run(args,cwd=ROOT):
    print('+',' '.join(map(str,args)),flush=True)
    subprocess.run(list(map(str,args)),cwd=cwd,check=True,env=ENV)

def data_bindings(all_swift=False):
    """Exercise language writers and independently decode their temporary output."""
    assert sys.platform=='darwin' and os.uname().machine=='arm64'
    library=OUT/'native/libflex_runtime.dylib'
    fixtures=ROOT/'tests/fixtures/data/wire'
    with temporary('builder-bindings') as tmp:
        run(['dart','analyze'],ROOT/'packages/dart')
        previous=ENV.get('FLEX_BUILDER_OUTPUT')
        ENV['FLEX_BUILDER_OUTPUT']=str(tmp/'swift')
        try:
            run(['swift','test','--scratch-path',tmp/'swift-build',
                 '-Xlinker','-L'+str(OUT/'native'),'-Xlinker','-rpath','-Xlinker',OUT/'native',
                 *([] if all_swift else ['--filter','DataTests'])],ROOT/'packages/swift')
        finally:
            if previous is None:ENV.pop('FLEX_BUILDER_OUTPUT',None)
            else:ENV['FLEX_BUILDER_OUTPUT']=previous
        run(['dart','run','test/data_smoke.dart',library,fixtures,tmp/'dart-jit'],ROOT/'packages/dart')
        binary=tmp/'data-aot'
        run(['dart','compile','exe','test/data_smoke.dart','-o',binary],ROOT/'packages/dart')
        run([binary,library,fixtures,tmp/'dart-aot'])
        run([sys.executable,'scripts/check_data_interop.py',library,
             '--binding-output',tmp/'swift','--binding-output',tmp/'dart-jit',
             '--binding-output',tmp/'dart-aot'])
        run([sys.executable,'scripts/check_fixtures.py'])

def main():
    p=argparse.ArgumentParser();p.add_argument('suite',choices=['core','data','apple','android']);a=p.parse_args()
    languages={'core':['rust'],'data':['dart','swift'],'apple':['dart','swift','rust'],'android':['kotlin','rust']}[a.suite]
    check_format(*languages)
    if a.suite=='data':data_bindings()
    elif a.suite=='core':
        with temporary('core-cargo') as cache:
            ENV['CARGO_TARGET_DIR']=str(cache)
            run(['cargo','clippy','--workspace','--all-targets','--locked','--','-D','warnings'])
            run(['cargo','test','--workspace','--locked'])
            run(['cargo','build','--lib','--locked'])
            library='libflex_runtime.dylib' if sys.platform=='darwin' else 'libflex_runtime.so'
            run([sys.executable,'scripts/check_data_interop.py',cache/'debug'/library])
            run([sys.executable,'scripts/check_fixtures.py'])
            run([sys.executable,'scripts/check_abi.py'])
            run([sys.executable,'scripts/dependency_manifest.py','--check'])
            run([sys.executable,'-m','unittest','discover','-s','tests/scripts'])
    elif a.suite=='apple':
        assert os.uname().machine=='arm64','Apple validation requires an arm64 Mac'
        try:
            run([sys.executable,'scripts/build.py','apple'])
            run([sys.executable,'scripts/check_artifacts.py','apple'])
            run([sys.executable,'scripts/check_exports.py'])
            run([sys.executable,'scripts/check_core_loading.py'])
            run([sys.executable,'scripts/smoke_data.py','macos'])
            with temporary('remote-helper') as helper_dir:
                helper=helper_dir/'FlexRpcHelper'
                sources=sorted((ROOT/'packages/swift/Sources/FlexBootstrap').glob('*.swift'))
                run(['xcrun','swiftc','-parse-as-library','-Osize','-g','-target','arm64-apple-macos13.0',
                     '-I',ROOT/'packages/swift/Sources/CFlexRuntime/include','-L',OUT/'native','-lflex_runtime',
                     '-Xlinker','-rpath','-Xlinker',OUT/'native',*sources,
                     ROOT/'tests/acceptance/native/RemoteHelper.swift','-o',helper])
                run(['dart','run','test/remote_smoke.dart',str(OUT/'native/libflex_runtime.dylib'),helper],ROOT/'packages/dart')
                binary=helper_dir/'remote-smoke'
                run(['dart','compile','exe','test/remote_smoke.dart','-o',binary],ROOT/'packages/dart')
                run([binary,OUT/'native/libflex_runtime.dylib',helper],ROOT/'packages/dart')
            data_bindings(all_swift=True)
            run(['dart','pub','get','--enforce-lockfile'],ROOT/'packages/dart')
            run(['dart','analyze'],ROOT/'packages/dart')
            run(['dart','run','test/runtime_smoke.dart',str(OUT/'native/libflex_runtime.dylib')],ROOT/'packages/dart')
            with temporary('runtime-aot') as tmp:
                binary=tmp/'runtime-smoke'
                run(['dart','compile','exe','test/runtime_smoke.dart','-o',binary],ROOT/'packages/dart')
                run([binary,OUT/'native/libflex_runtime.dylib'])
            run(['dart','run','test/resources_smoke.dart',str(OUT/'native/libflex_runtime.dylib')],ROOT/'packages/dart')
            run(['dart','run','test/bootstrap_smoke.dart',str(OUT/'native/libflex_runtime.dylib')],ROOT/'packages/dart')
            run(['dart','run','test/rpc_smoke.dart',str(OUT/'native/libflex_runtime.dylib')],ROOT/'packages/dart')
            run(['dart','run','test/stream_smoke.dart',str(OUT/'native/libflex_runtime.dylib')],ROOT/'packages/dart')
            with temporary('dart-aot') as tmp:
                binary=tmp/'bootstrap-smoke'
                run(['dart','compile','exe','test/bootstrap_smoke.dart','-o',str(binary)],ROOT/'packages/dart')
                run([binary,OUT/'native/libflex_runtime.dylib'])
                binary=tmp/'rpc-smoke'
                run(['dart','compile','exe','test/rpc_smoke.dart','-o',str(binary)],ROOT/'packages/dart')
                run([binary,OUT/'native/libflex_runtime.dylib'])
                binary=tmp/'stream-smoke'
                run(['dart','compile','exe','test/stream_smoke.dart','-o',str(binary)],ROOT/'packages/dart')
                run([binary,OUT/'native/libflex_runtime.dylib'])
        finally:remove(ROOT/'packages/swift/.build')
    else:
        sdk=pathlib.Path(os.environ.get('ANDROID_HOME',str(pathlib.Path.home()/'Library/Android/sdk')))
        ndk=pathlib.Path(os.environ.get('ANDROID_NDK_HOME',str(sdk/'ndk/27.3.13750724')))
        host='darwin-x86_64' if sys.platform=='darwin' else 'linux-x86_64'
        with temporary('android-clippy') as tmp:
            ENV['CARGO_TARGET_DIR']=str(tmp)
            ENV['CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER']=str(ndk/'toolchains/llvm/prebuilt'/host/'bin/aarch64-linux-android26-clang')
            run(['cargo','clippy','--locked','--target','aarch64-linux-android','--lib','--','-D','warnings'])
        run([sys.executable,'scripts/build.py','android'])
        run([sys.executable,'scripts/check_artifacts.py','android'])
if __name__=='__main__':main()
