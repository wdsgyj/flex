#!/usr/bin/env python3
"""Build native host probes for the pure Dart package; retain only runnable Apps."""
import argparse, json, os, shutil, subprocess
from build_support import ROOT, OUT, app_build_lock, temporary, publish, remove, latest_outputs, build_lock, check_format
APP=ROOT/'tests/acceptance'
PRODUCTS=OUT
def run(args,cwd=ROOT):
    subprocess.run(list(map(str,args)),cwd=cwd,check=True,env={**os.environ,'PUB_HOSTED_URL':'https://pub.dev'})
def apple(device):
    run(['flutter','build','ios','--config-only','--simulator'],APP)
    run(['flutter','build','macos','--config-only'],APP)
    for platform in ['ios','macos']:run(['pod','install'],APP/platform)
    if device=='booted':
        devices=json.loads(subprocess.check_output(['xcrun','simctl','list','devices','available','-j']))['devices']
        device=next(d['udid'] for values in devices.values() for d in values if d['state']=='Booted' and 'iPhone' in d['name'])
    builds=[('ios-sim','ios','Debug','iphonesimulator',f'platform=iOS Simulator,id={device}','Runner.app'),
            ('ios-device','ios','Release','iphoneos','generic/platform=iOS','Runner.app'),
            ('macos','macos','Release','macosx','platform=macOS,arch=arm64','flex_acceptance.app')]
    for name,platform,mode,sdk,destination,filename in builds:
        target=PRODUCTS/'apps'/name
        symbols=target/'symbols'
        native=symbols/'native';native.mkdir(parents=True)
        dart=symbols/'dart'
        with temporary(name) as derived:
            run(['xcodebuild','-quiet','-workspace',APP/platform/'Runner.xcworkspace','-scheme','Runner',
                 '-configuration',mode,'-sdk',sdk,'-destination',destination,'-derivedDataPath',derived,
                 'ARCHS=arm64','ONLY_ACTIVE_ARCH=YES','DEBUG_INFORMATION_FORMAT=dwarf-with-dsym','ENABLE_DEBUG_DYLIB=NO',
                 *(['SWIFT_OPTIMIZATION_LEVEL=-Osize','GCC_OPTIMIZATION_LEVEL=s','DEAD_CODE_STRIPPING=YES',
                    'TREE_SHAKE_ICONS=true',f'SPLIT_DEBUG_INFO={dart}'] if mode=='Release' else []),
                 *(['CODE_SIGNING_ALLOWED=NO'] if platform=='ios' else []),'build'])
            product=mode if platform=='macos' else mode+'-'+sdk
            folder=derived/'Build/Products'/product
            for dsym in folder.glob('*.dSYM'):
                if prepare_apple_symbols(dsym):publish(dsym,native/dsym.name)
            slice={'ios-sim':'ios-arm64-simulator','ios-device':'ios-arm64','macos':'macos-arm64'}[name]
            if not (native/'FlexRuntime.framework.dSYM').exists():
                shutil.copytree(OUT/'apple/FlexRuntime.xcframework'/slice/'dSYMs/FlexRuntime.framework.dSYM',native/'FlexRuntime.framework.dSYM')
            app=folder/filename
            if platform=='macos':build_remote_helper(app,native)
            if mode=='Release':strip_apple_app(app,platform=='macos')
            publish(app,target/filename)

def build_remote_helper(app,symbols):
    helper=app/'Contents/MacOS/FlexRpcHelper'
    sources=sorted((ROOT/'packages/swift/Sources/FlexBootstrap').glob('*.swift'))
    run(['xcrun','swiftc','-parse-as-library','-Osize','-g','-target','arm64-apple-macos13.0',
         '-I',ROOT/'packages/swift/Sources/CFlexRuntime/include',
         '-F',app/'Contents/Frameworks','-framework','FlexRuntime',
         '-Xlinker','-rpath','-Xlinker','@executable_path/../Frameworks',
         *sources,ROOT/'tests/acceptance/native/RemoteHelper.swift','-o',helper])
    # swiftc links its dSYM before deleting temporary object files. Running
    # dsymutil again afterward would replace it with an empty symbol bundle.
    publish(helper.parent/'FlexRpcHelper.dSYM',symbols/'FlexRpcHelper.dSYM')
    run(['strip','-S','-x',helper])
    run(['codesign','--force','--sign','-','--entitlements',ROOT/'tests/acceptance/native/Helper.entitlements',helper])

def prepare_apple_symbols(dsym):
    useful=False
    for dwarf in (dsym/'Contents/Resources/DWARF').iterdir():
        arches=subprocess.check_output(['lipo','-archs',dwarf],text=True).split()
        if arches!=['arm64']:
            thin=dwarf.with_suffix('.arm64')
            run(['lipo',dwarf,'-thin','arm64','-output',thin]);thin.replace(dwarf)
        sections=subprocess.check_output(['otool','-l',dwarf],text=True)
        useful|='__debug_info' in sections and '__debug_line' in sections
    # Flutter produces an empty App dSYM when Dart DWARF is split into .symbols.
    return useful

def strip_apple_app(app,sign):
    # Keep exports used by Dart/FFI; discard local symbols and DWARF after dSYM extraction.
    seen=set()
    for file in app.rglob('*'):
        if not file.is_file() or file.resolve() in seen:continue
        seen.add(file.resolve())
        with file.open('rb') as stream:magic=stream.read(4)
        if magic in [b'\xcf\xfa\xed\xfe',b'\xfe\xed\xfa\xcf',b'\xca\xfe\xba\xbe',b'\xbe\xba\xfe\xca']:
            run(['strip','-S','-x',file])
    if sign:
        helper=app/'Contents/MacOS/FlexRpcHelper'
        if helper.exists():run(['codesign','--force','--sign','-','--entitlements',ROOT/'tests/acceptance/native/Helper.entitlements',helper])
        for bundle in sorted(app.rglob('*.framework'),key=lambda p:len(p.parts),reverse=True):
            run(['codesign','--force','--sign','-','--preserve-metadata=identifier,entitlements,flags,runtime',bundle])
        run(['codesign','--force','--sign','-','--preserve-metadata=identifier,entitlements,flags,runtime',app])

def android():
    target=PRODUCTS/'apps/android'
    symbols=target/'symbols';symbols.mkdir()
    run(['python3','scripts/build_loader_probe.py'])
    run(['flutter','build','apk','--release','--target-platform','android-arm64',
         '--tree-shake-icons','--split-debug-info='+str(symbols/'dart')],APP)
    publish(APP/'build/app/outputs/mapping/release/mapping.txt',symbols/'mapping.txt')
    shutil.copytree(OUT/'symbols/android',symbols/'native')
    publish(APP/'build/app/outputs/flutter-apk/app-release.apk',target/'app-release.apk')

def main():
    global PRODUCTS
    p=argparse.ArgumentParser();p.add_argument('platform',choices=['apple','android']);p.add_argument('--simulator',default='booted');a=p.parse_args()
    check_format('dart','rust','kotlin' if a.platform=='android' else 'swift')
    paths=['apps/android'] if a.platform=='android' else ['apps/ios-sim','apps/ios-device','apps/macos']
    with app_build_lock(), build_lock(a.platform), latest_outputs(paths) as PRODUCTS:
        try:
            run(['flutter','pub','get','--enforce-lockfile'],APP)
            run(['flutter','analyze'],APP)
            run(['flutter','test'],APP)
            if a.platform=='android':android()
            else:apple(a.simulator)
            run(['python3','scripts/check_artifacts.py',a.platform,'--apps','--apps-root',PRODUCTS/'apps'])
        finally:
            remove(APP/'build')
            remove(APP/'android/.gradle')
            remove(APP/'android/.kotlin')
            remove(APP/'.dart_tool/flutter_build')
            remove(APP/'android/app/src/main/assets/loader-probe.dex')
            # Xcode otherwise recreates old DerivedData output directories from these lists.
            for name in ['FlutterInputs.xcfilelist','FlutterOutputs.xcfilelist']:
                file=APP/'macos/Flutter/ephemeral'/name
                if file.exists():file.write_text('')
if __name__=='__main__':main()
