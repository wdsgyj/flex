#!/usr/bin/env python3
"""Check shipped architecture, dynamic ABI exports, UUIDs and Android page alignment."""
import argparse, os, pathlib, plistlib, re, subprocess, zipfile
from build_support import temporary
root = pathlib.Path(__file__).resolve().parents[1]
p = argparse.ArgumentParser(); p.add_argument('platform', choices=['apple','android']); p.add_argument('--apps', action='store_true')
p.add_argument('--output-root',type=pathlib.Path,default=root/'build')
p.add_argument('--apps-root',type=pathlib.Path)
a = p.parse_args();out=a.output_root;apps_root=a.apps_root or out/'apps'
def output(args): return subprocess.check_output(list(map(str,args)), text=True)
def apple_symbols(binary,dsym):
    assert dsym.is_dir(),dsym
    assert output(['dwarfdump','--uuid',binary]).split()[1] == output(['dwarfdump','--uuid',dsym]).split()[1],binary
    dwarf=next((dsym/'Contents/Resources/DWARF').iterdir())
    assert output(['lipo','-archs',dwarf]).strip()=='arm64',dwarf
    sections=output(['otool','-l',dwarf])
    assert '__debug_info' in sections and '__debug_line' in sections,dsym
def apple_stripped(binary):
    assert '__DWARF' not in output(['otool','-l',binary]),binary
    locals=[line for line in output(['nm','-U',binary]).splitlines() if len(line.split())>=3 and line.split()[-2] in {'t','d','s','b'}]
    assert not locals,(binary,locals[:3])
def elf_symbols(binary,symbols,compare_text=True):
    assert symbols.is_file(),symbols
    ids=[]
    for file in [binary,symbols]:
        match=re.search(r'Build ID: (\w+)',output([bin/'llvm-readelf','-n',file]))
        assert match,file
        ids.append(match[1])
    assert ids[0]==ids[1],(binary,symbols)
    assert '.debug_info' in output([bin/'llvm-readelf','-SW',symbols]),symbols
    # Build IDs alone do not catch a mistakenly changed text section.
    if not compare_text:return
    with temporary('check-text') as tmp:
        for index,file in enumerate([binary,symbols]):
            subprocess.run([str(bin/'llvm-objcopy'),'--dump-section',f'.text={tmp/str(index)}',str(file)],check=True)
        assert (tmp/'0').read_bytes()==(tmp/'1').read_bytes(),binary
def elf_stripped(binary):
    sections=output([bin/'llvm-readelf','-SW',binary])
    assert '.debug_info' not in sections and '.symtab' not in sections,binary
def dart_symbols(directory):
    symbols=list(directory.glob('*.symbols'))
    assert symbols and all(p.stat().st_size>0 for p in symbols),directory
expected = set(re.findall(r'\b(flex_\w+)\(', ''.join(p.read_text() for p in (root/'runtime/include').glob('*.h'))))
if a.platform == 'apple':
    xc = out/'apple/FlexRuntime.xcframework'
    libraries = plistlib.loads((xc/'Info.plist').read_bytes())['AvailableLibraries']
    assert len(libraries) == 3, libraries
    for item in libraries:
        assert item['SupportedArchitectures'] == ['arm64'], item
        fw = xc/item['LibraryIdentifier']/item['LibraryPath']
        assert output(['lipo','-archs',fw/'FlexRuntime']).strip() == 'arm64'
        names = {line.split()[-1][1:] for line in output(['nm','-gU',fw/'FlexRuntime']).splitlines() if line.split() and line.split()[-1].startswith('_flex_')}
        assert names == expected, names ^ expected
        assert '@rpath/FlexRuntime.framework/FlexRuntime' in output(['otool','-D',fw/'FlexRuntime'])
        load_commands=output(['otool','-l',fw/'FlexRuntime'])
        minimum='12.0' if item['SupportedPlatform']=='macos' else '15.0'
        assert re.search(r'\bminos '+re.escape(minimum)+r'\b',load_commands),item
        assert plistlib.loads((fw/('Resources/Info.plist' if item['SupportedPlatform']=='macos' else 'Info.plist')).read_bytes())['CFBundleShortVersionString']=='1.0.0'
        transport_enabled=b'flex-rpc-listen' in (fw/'FlexRuntime').read_bytes()
        assert transport_enabled==(item['SupportedPlatform']=='macos'),item['LibraryIdentifier']
        dsym = xc/item['LibraryIdentifier']/'dSYMs/FlexRuntime.framework.dSYM'
        apple_symbols(fw/'FlexRuntime',dsym)
        apple_stripped(fw/'FlexRuntime')
        subprocess.run(['codesign','--verify','--strict',str(fw)],check=True)
        print('verified arm64 dynamic framework, exports, signature and dSYM:',item['LibraryIdentifier'])
    apple_symbols(out/'native/libflex_runtime.dylib',out/'native/libflex_runtime.dylib.dSYM')
    apple_stripped(out/'native/libflex_runtime.dylib')
    address=next(line.split()[0] for line in output(['nm','-gU',out/'native/libflex_runtime.dylib']).splitlines() if line.endswith(' _flex_command'))
    symbolicated=output(['atos','-arch','arm64','-o',out/'native/libflex_runtime.dylib.dSYM/Contents/Resources/DWARF/libflex_runtime.dylib','0x'+address])
    assert 'abi.rs:' in symbolicated,symbolicated
else:
    sdk = pathlib.Path(os.environ.get('ANDROID_HOME',str(pathlib.Path.home()/'Library/Android/sdk')))
    ndk = pathlib.Path(os.environ.get('ANDROID_NDK_HOME',str(sdk/'ndk/27.3.13750724')))
    host = 'darwin-x86_64' if os.uname().sysname=='Darwin' else 'linux-x86_64'
    bin = ndk/'toolchains/llvm/prebuilt'/host/'bin'
    aar = out/'android/flex-runtime.aar'
    with zipfile.ZipFile(aar) as z, temporary('check-elf') as tmp:
        libs = [name for name in z.namelist() if name.endswith('.so')]
        assert libs == ['jni/arm64-v8a/libflex_runtime.so'], libs
        assert any(name.endswith('proguard.txt') for name in z.namelist())
        import xml.etree.ElementTree as ET
        manifest=ET.fromstring(z.read('AndroidManifest.xml'))
        assert manifest.find('uses-sdk').get('{http://schemas.android.com/apk/res/android}minSdkVersion')=='26'
        so = tmp/'libflex_runtime.so';so.write_bytes(z.read(libs[0]))
        names = {line.split()[-1] for line in output([bin/'llvm-nm','-D','--defined-only',so]).splitlines()}
        assert names == expected | {'JNI_OnLoad'}, names ^ expected
        assert 'AArch64' in output([bin/'llvm-readelf','-h',so])
        loads = [line for line in output([bin/'llvm-readelf','-lW',so]).splitlines() if line.strip().startswith('LOAD')]
        assert loads and all(int(line.split()[-1],16)>=16384 for line in loads), loads
        # Check all non-weak imports against NDK API26 stubs, independently of
        # which newer Android version happens to run the emulator acceptance.
        sysroot=bin.parent/'sysroot/usr/lib/aarch64-linux-android/26'
        needed=re.findall(r'\(NEEDED\).*?\[(.*?)\]',output([bin/'llvm-readelf','-d',so]))
        available=set()
        for name in needed:
            stub=sysroot/name
            assert stub.is_file(),('unexpected native dependency',name)
            for line in output([bin/'llvm-readelf','--dyn-syms','-W',stub]).splitlines():
                fields=line.split()
                if len(fields)>=8 and fields[6]!='UND':available.add(fields[7].split('@')[0])
        required=set()
        for line in output([bin/'llvm-readelf','--dyn-syms','-W',so]).splitlines():
            fields=line.split()
            if len(fields)>=8 and fields[6]=='UND' and fields[4]!='WEAK':required.add(fields[7].split('@')[0])
        assert required<=available,('imports unavailable on API26',required-available)
        elf_symbols(so,out/'symbols/android/arm64-v8a/libflex_runtime.so')
        elf_stripped(so)
        address=next(line.split()[0] for line in output([bin/'llvm-nm','-D','--defined-only',so]).splitlines() if line.endswith(' flex_command'))
        symbolicated=output([bin/'llvm-addr2line','-e',out/'symbols/android/arm64-v8a/libflex_runtime.so','0x'+address])
        assert 'abi.rs:' in symbolicated,symbolicated
    print('verified arm64 AAR, JNI/FFI exports, 16 KiB alignment, strip and matching native symbols')
if a.apps:
    if a.platform == 'apple':
        apps = [apps_root/'ios-sim/Runner.app',
                apps_root/'ios-device/Runner.app',
                apps_root/'macos/flex_acceptance.app']
        for app in apps:
            assert app.is_dir(), app
            seen = set()
            for file in app.rglob('*'):
                if not file.is_file() or file.resolve() in seen: continue
                seen.add(file.resolve())
                with file.open('rb') as stream: magic = stream.read(4)
                if magic in [b'\xcf\xfa\xed\xfe',b'\xfe\xed\xfa\xcf',b'\xca\xfe\xba\xbe',b'\xbe\xba\xfe\xca']:
                    assert output(['lipo','-archs',file]).strip()=='arm64', file
                    if app.parent.name!='ios-sim':apple_stripped(file)
            mac=app.parent.name=='macos'
            executable=app/'Contents/MacOS/flex_acceptance' if mac else app/'Runner'
            frameworks=app/'Contents/Frameworks' if mac else app/'Frameworks'
            symbols=app.parent/'symbols'
            apple_symbols(executable,symbols/'native'/f'{app.name}.dSYM')
            apple_symbols(frameworks/'FlexRuntime.framework/FlexRuntime',symbols/'native/FlexRuntime.framework.dSYM')
            for dsym in (symbols/'native').glob('*.framework.dSYM'):
                name=dsym.name.removesuffix('.framework.dSYM')
                apple_symbols(frameworks/(name+'.framework')/name,dsym)
            if app.parent.name!='ios-sim':dart_symbols(symbols/'dart')
            if mac:apple_symbols(app/'Contents/MacOS/FlexRpcHelper',symbols/'native/FlexRpcHelper.dSYM')
            if mac:subprocess.run(['codesign','--verify','--deep','--strict',str(app)],check=True)
            print('verified all bundled Mach-O architectures:',app.name)
    else:
        apk = apps_root/'android/app-release.apk'
        symbols=apk.parent/'symbols'
        dart_symbols(symbols/'dart')
        assert (symbols/'mapping.txt').stat().st_size>0
        with zipfile.ZipFile(apk) as z,temporary('check-apk') as tmp:
            libs = [name for name in z.namelist() if name.startswith('lib/') and name.endswith('.so')]
            assert libs and all(name.startswith('lib/arm64-v8a/') for name in libs), libs
            for name in libs:
                header=z.read(name)[:20]
                assert header[:6]==b'\x7fELF\x02\x01' and int.from_bytes(header[18:20],'little')==183,name
                so=tmp/pathlib.Path(name).name;so.write_bytes(z.read(name))
                elf_stripped(so)
                if name.endswith('/libflex_runtime.so'):elf_symbols(so,symbols/'native/arm64-v8a/libflex_runtime.so')
                if name.endswith('/libapp.so'):
                    elf_symbols(so,symbols/'dart/app.android-arm64.symbols',compare_text=False)
        print('verified APK AArch64, strip, matching native/Dart symbols and R8 mapping')
