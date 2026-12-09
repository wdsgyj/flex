#!/usr/bin/env python3
"""C data ABI probe linked to current stripped target library; no retained output."""
import argparse, os, pathlib, subprocess, zipfile
from build_support import ROOT, OUT, temporary
def run(args,**kw):
    print('+',' '.join(map(str,args)),flush=True)
    subprocess.run(list(map(str,args)),check=True,**kw)
def main():
    p=argparse.ArgumentParser();p.add_argument('platform',choices=['macos','ios','android']);p.add_argument('--device');a=p.parse_args()
    with temporary('data-abi-probe') as tmp:
        source=ROOT/'tests/fixtures/data/abi_probe.c';binary=tmp/'data-probe'
        common=['-std=c11','-Wall','-Wextra','-Werror','-Os','-I',ROOT/'runtime/include',source]
        if a.platform=='android':
            sdk=pathlib.Path(os.environ.get('ANDROID_HOME',str(pathlib.Path.home()/'Library/Android/sdk')))
            ndk=pathlib.Path(os.environ.get('ANDROID_NDK_HOME',str(sdk/'ndk/27.3.13750724')))
            host='darwin-x86_64' if os.uname().sysname=='Darwin' else 'linux-x86_64'
            clang=ndk/'toolchains/llvm/prebuilt'/host/'bin/aarch64-linux-android26-clang'
            with zipfile.ZipFile(OUT/'android/flex-runtime.aar') as z:(tmp/'libflex_runtime.so').write_bytes(z.read('jni/arm64-v8a/libflex_runtime.so'))
            run([clang,*common,'-L',tmp,'-lflex_runtime','-Wl,-rpath,$ORIGIN','-o',binary])
            adb=[sdk/'platform-tools/adb',*(['-s',a.device] if a.device else [])]
            remote='/data/local/tmp/flex-data-abi-probe'
            run([*adb,'shell','mkdir','-p',remote])
            try:
                run([*adb,'push',binary,tmp/'libflex_runtime.so',remote+'/'])
                run([*adb,'shell','chmod','700',remote+'/data-probe'])
                run([*adb,'shell',remote+'/data-probe'])
            finally:run([*adb,'shell','rm','-rf',remote])
        elif a.platform=='macos':
            run(['xcrun','clang',*common,'-arch','arm64','-mmacosx-version-min=12.0','-L',OUT/'native','-lflex_runtime','-Wl,-rpath,'+str(OUT/'native'),'-o',binary])
            run([binary])
        else:
            fw=OUT/'apple/FlexRuntime.xcframework/ios-arm64-simulator'
            run(['xcrun','--sdk','iphonesimulator','clang',*common,'-target','arm64-apple-ios15.0-simulator','-F',fw,'-framework','FlexRuntime','-Wl,-rpath,'+str(fw),'-o',binary])
            run(['codesign','--force','--sign','-',binary])
            run(['xcrun','simctl','spawn',a.device or 'booted',binary])
if __name__=='__main__':main()
