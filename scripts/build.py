#!/usr/bin/env python3
"""Build release native artifacts; no static Core is shipped to bindings."""
import argparse, os, pathlib, shutil, subprocess, sys
ROOT=pathlib.Path(__file__).resolve().parents[1]
OUT=ROOT/'build'
from build_support import temporary, remove, latest_outputs, build_lock, check_format
CACHE=None
def run(args, **kwargs):
    print('+', ' '.join(map(str,args)), flush=True)
    subprocess.run(list(map(str,args)),check=True,cwd=ROOT,**kwargs)
def exports():
    import re
    names=re.findall(r'\b(flex_\w+)\(', ''.join(p.read_text() for p in (ROOT/'runtime/include').glob('*.h')))
    return sorted(set(names))
def cargo(target, extra=None):
    env=os.environ.copy()
    if extra: env.update(extra)
    env["CARGO_TARGET_DIR"]=str(CACHE)
    run(['cargo','build','--locked','--release','--target',target],env=env)
def apple():
    names=exports()
    for unsupported in ["x86_64-apple-ios", "x86_64-apple-darwin"]:
        shutil.rmtree(OUT/"apple"/unsupported, ignore_errors=True)
    (ROOT/'runtime/platform/apple/exports.txt').write_text(''.join('_'+n+'\n' for n in names))
    slices=[('aarch64-apple-ios','iphoneos','iPhoneOS','arm64','15.0'),('aarch64-apple-ios-sim','iphonesimulator','iPhoneSimulator','arm64','15.0'),('aarch64-apple-darwin','macosx','MacOSX','arm64','12.0')]
    frameworks={}
    for target,sdk,platform,arch,minimum in slices:
        env={'RUSTFLAGS':f'-C link-arg=-Wl,-exported_symbols_list,{ROOT}/runtime/platform/apple/exports.txt', 'IPHONEOS_DEPLOYMENT_TARGET':'15.0','MACOSX_DEPLOYMENT_TARGET':'12.0'}
        cargo(target,env)
        group='ios' if sdk=='iphoneos' else 'ios-sim' if sdk=='iphonesimulator' else 'macos'
        fw=OUT/'apple'/target/'FlexRuntime.framework';fw.mkdir(parents=True,exist_ok=True)
        source=CACHE/target/'release/libflex_runtime.dylib'
        shutil.copy2(source,fw/'FlexRuntime')
        run(['install_name_tool','-id','@rpath/FlexRuntime.framework/FlexRuntime',fw/'FlexRuntime'])
        run(['dsymutil',source,'-o',str(fw)+'.dSYM'])
        run(['strip','-S','-x',fw/'FlexRuntime'])
        headers=fw/'Headers';headers.mkdir(exist_ok=True)
        for header in (ROOT/'runtime/include').glob('*.h'):shutil.copy2(header,headers)
        modules=fw/'Modules';modules.mkdir(exist_ok=True)
        (modules/'module.modulemap').write_text('framework module FlexRuntime { umbrella header "flex_runtime.h" export * }\n')
        import plistlib
        (fw/'Info.plist').write_bytes(plistlib.dumps({'CFBundleIdentifier':'dev.flex.runtime','CFBundleName':'FlexRuntime','CFBundleExecutable':'FlexRuntime','CFBundlePackageType':'FMWK','CFBundleVersion':'1','CFBundleShortVersionString':'1.0.0','CFBundleSupportedPlatforms':[platform],'MinimumOSVersion':minimum}))
        frameworks.setdefault(group,[]).append(fw)
    combined=[]
    for group,items in frameworks.items():
        fw=OUT/'apple'/group/'FlexRuntime.framework'
        if fw.exists():shutil.rmtree(fw)
        shutil.copytree(items[0],fw)
        if len(items)>1: run(['lipo','-create',*[p/'FlexRuntime' for p in items],'-output',fw/'FlexRuntime'])
        if group=='macos':
            # macOS frameworks use a versioned bundle, unlike iOS shallow ones.
            version=fw/'Versions/A';version.mkdir(parents=True)
            for name in ['FlexRuntime','Headers','Modules']:
                shutil.move(str(fw/name),version/name)
                (fw/name).symlink_to('Versions/Current/'+name)
            resources=version/'Resources';resources.mkdir()
            shutil.move(str(fw/'Info.plist'),resources/'Info.plist')
            (fw/'Resources').symlink_to('Versions/Current/Resources')
            (fw/'Versions/Current').symlink_to('A')
        dsym=pathlib.Path(str(fw)+'.dSYM')
        if dsym.exists():shutil.rmtree(dsym)
        shutil.copytree(pathlib.Path(str(items[0])+'.dSYM'),dsym)
        if len(items)>1:
            run(['lipo','-create',*[pathlib.Path(str(p)+'.dSYM')/'Contents/Resources/DWARF/libflex_runtime.dylib' for p in items],'-output',dsym/'Contents/Resources/DWARF/libflex_runtime.dylib'])
        run(['codesign','--force' ,'--sign',os.environ.get('FLEX_CODESIGN_IDENTITY','-'),fw])
        combined.append(fw)
    xc=OUT/'apple/FlexRuntime.xcframework'
    if xc.exists():shutil.rmtree(xc)
    args=['xcodebuild','-create-xcframework']
    for fw in combined:args+=['-framework',fw,'-debug-symbols',pathlib.Path(str(fw)+'.dSYM')]
    run(args+['-output',xc])
    # Plain macOS dylib for SPM, Dart CLI, ABI tests.
    lib=OUT/'native';lib.mkdir(parents=True,exist_ok=True)
    shutil.copy2(CACHE/'aarch64-apple-darwin/release/libflex_runtime.dylib',lib)
    run(['dsymutil',CACHE/'aarch64-apple-darwin/release/libflex_runtime.dylib','-o',lib/'libflex_runtime.dylib.dSYM'])
    run(['install_name_tool','-id','@rpath/libflex_runtime.dylib',lib/'libflex_runtime.dylib'])
    run(['strip','-S','-x',lib/'libflex_runtime.dylib'])
    run(['codesign','--force','--sign','-',lib/'libflex_runtime.dylib'])
def android():
    sdk=pathlib.Path(os.environ.get('ANDROID_HOME',str(pathlib.Path.home()/'Library/Android/sdk')))
    ndk=pathlib.Path(os.environ.get('ANDROID_NDK_HOME',str(sdk/'ndk/27.3.13750724')))
    host='darwin-x86_64' if os.uname().sysname=='Darwin' else 'linux-x86_64'
    bin=ndk/'toolchains/llvm/prebuilt'/host/'bin'
    shutil.rmtree(ROOT/'packages/kotlin/src/main/jniLibs/x86_64',ignore_errors=True)
    shutil.rmtree(OUT/'symbols/android/x86_64',ignore_errors=True)
    names=exports()+['JNI_OnLoad']
    # Rust cdylib applies its own export script. Use its exported ABI plus JNI
    # no_mangle entries; verify the final dynamic table against this allowlist.
    (ROOT/'runtime/platform/android/exports.txt').write_text('\n'.join(sorted(names))+'\n')
    for target,abi,clang in [('aarch64-linux-android','arm64-v8a','aarch64-linux-android26-clang')]:
        env={f'CARGO_TARGET_{target.upper().replace("-","_")}_LINKER':str(bin/clang),'RUSTFLAGS':'-C link-arg=-Wl,-z,max-page-size=16384 -C link-arg=-Wl,--build-id=sha1'}
        cargo(target,env)
        dest=ROOT/'packages/kotlin/src/main/jniLibs'/abi;dest.mkdir(parents=True,exist_ok=True)
        shutil.copy2(CACHE/target/'release/libflex_runtime.so',dest)
        symbols=OUT/'symbols/android'/abi;symbols.mkdir(parents=True,exist_ok=True)
        shutil.copy2(dest/'libflex_runtime.so',symbols)
        run([bin/'llvm-strip','--strip-unneeded',dest/'libflex_runtime.so'])
        output=subprocess.check_output([str(bin/'llvm-nm'),'-D','--defined-only',str(dest/'libflex_runtime.so')],text=True)
        actual={line.split()[-1] for line in output.splitlines()}
        if set(names)!=actual:raise RuntimeError(f'Android export mismatch {actual^set(names)}')
    run(['gradle','--quiet','--no-daemon','-p','packages/kotlin','assembleRelease'],env={**os.environ,'ANDROID_HOME':str(sdk)})
    dest=OUT/'android/flex-runtime.aar';dest.parent.mkdir(exist_ok=True)
    shutil.copy2(ROOT/'packages/kotlin/build/outputs/aar/flex-bootstrap-android-release.aar',dest)
if __name__=='__main__':
    p=argparse.ArgumentParser();p.add_argument('platform',choices=['apple','android']);a=p.parse_args()
    check_format('rust', *(['kotlin'] if a.platform=='android' else []))
    OUT.mkdir(exist_ok=True)
    try:
        paths=['apple','native'] if a.platform=='apple' else ['android','symbols/android']
        with build_lock(a.platform), latest_outputs(paths) as OUT:
            with temporary(a.platform+'-cargo') as CACHE:
                (apple if a.platform=='apple' else android)()
            if a.platform=='apple':
                for path in (OUT/'apple').glob('*'):
                    if path.name!='FlexRuntime.xcframework': remove(path)
            run([sys.executable,'scripts/check_artifacts.py',a.platform,'--output-root',OUT])
    finally:
        if a.platform=='android':
            remove(ROOT/'packages/kotlin/build')
            remove(ROOT/'packages/kotlin/.gradle')
            remove(ROOT/'packages/kotlin/.kotlin')
            remove(ROOT/'packages/kotlin/src/main/jniLibs')
