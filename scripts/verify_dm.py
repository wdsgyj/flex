#!/usr/bin/env python3
"""Real, same-process DM AOT VM <-> Flutter AOT VM acceptance on macOS arm64.
The DM SDK is an external, explicit input; never modifies or rebuilds DM itself.
"""
import argparse
import os
import pathlib
import re
import shutil
import subprocess

from build_support import ROOT, OUT, app_build_lock, temporary, latest_outputs, remove, publish
from build_acceptance import APP, prepare_apple_symbols, strip_apple_app
from smoke_app import capture


def run(args, cwd=ROOT):
    print('+', ' '.join(map(str, args)), flush=True)
    subprocess.run(list(map(str, args)), cwd=cwd, check=True,
                   env={**os.environ, 'PUB_HOSTED_URL': 'https://pub.dev'})


def verify_symbols(image, dsym):
    def uuids(path):
        output = subprocess.check_output(['dwarfdump', '--uuid', path], text=True)
        return set(re.findall(r'UUID: ([A-F0-9-]+) \(([^)]+)\)', output))
    identity = uuids(image)
    if not identity or identity != uuids(dsym):
        raise RuntimeError(f'Mismatched symbols: {image}')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--dm-sdk', type=pathlib.Path, required=True)
    args = parser.parse_args()
    sdk = args.dm_sdk.expanduser().resolve()
    for relative in ['bin/dart', 'bin/dmr', 'include/internal/dm_session.h']:
        if not (sdk/relative).is_file():
            parser.error(f'Missing DM SDK input: {sdk/relative}')
    if os.uname().sysname != 'Darwin' or os.uname().machine != 'arm64':
        parser.error('This acceptance host requires macOS arm64')
    if not (OUT/'apple/FlexRuntime.xcframework/macos-arm64/FlexRuntime.framework/FlexRuntime').exists():
        parser.error('Build the native Core first: python3 scripts/build.py apple')
    configs = [APP/'macos/Flutter/ephemeral/Flutter-Generated.xcconfig',
               APP/'macos/Flutter/ephemeral/flutter_export_environment.sh']
    with app_build_lock(), temporary('dm-e2e') as tmp, latest_outputs(['apps/dm-e2e']) as staged:
        saved = {p: p.read_bytes() if p.exists() else None for p in configs}
        try:
            run([sdk/'bin/dart', 'pub', 'get', '--enforce-lockfile'], ROOT/'tests/dm')
            run([sdk/'bin/dart', 'analyze'], ROOT/'tests/dm')
            run([sdk/'bin/dmr', 'build', '-C', ROOT/'tests/dm', '-target', 'macos-arm64',
                 '-mode', 'release', '-buildmode', 'c-archive', '-no-obfuscate',
                 '-debug-info', tmp/'dm-symbols', '-o', tmp/'dm'])
            archives = list((tmp/'dm').glob('*.a'))
            if len(archives) != 1:
                raise RuntimeError(f'Expected one combined DM program archive, got {archives}')
            exports = tmp/'dm.exports'
            exports.write_text('_flex_dm_test_start\n_flex_dm_test_status\n_flex_dm_test_error\n')
            dylib = tmp/'libflex_dm_test.dylib'
            host_object = tmp/'host.o'
            run(['xcrun', 'clang++', '-std=c++17', '-c', '-arch', 'arm64',
                 '-mmacosx-version-min=14.0', '-Oz', '-g',
                 '-I', sdk/'include', ROOT/'tests/dm/host.cc', '-o', host_object])
            run(['xcrun', 'clang++', '-dynamiclib', '-arch', 'arm64',
                 '-mmacosx-version-min=14.0', host_object, archives[0],
                 '-Wl,-exported_symbols_list,'+str(exports), '-Wl,-dead_strip',
                 '-install_name', '@rpath/libflex_dm_test.dylib',
                 '-framework', 'CoreFoundation', '-framework', 'Security',
                 '-framework', 'CoreServices', '-framework', 'Foundation',
                 '-lz', '-liconv', '-lresolv', '-o', dylib])
            run(['dsymutil', dylib])
            actual = {row.split()[-1] for row in subprocess.check_output(['nm', '-gU', dylib], text=True).splitlines() if row.split()}
            if actual != set(exports.read_text().splitlines()):
                raise RuntimeError(f'Unexpected DM dynamic exports: {actual}')

            run(['flutter', 'pub', 'get', '--enforce-lockfile'], APP)
            run(['flutter', 'analyze'], APP)
            run(['flutter', 'build', 'macos', '--config-only', '--release',
                 '--dart-define=flex.dmE2E=true'], APP)
            run(['pod', 'install'], APP/'macos')
            destination = staged/'apps/dm-e2e'
            symbols = destination/'symbols'
            symbols.mkdir()
            run(['xcodebuild', '-quiet', '-workspace', APP/'macos/Runner.xcworkspace',
                 '-scheme', 'Runner', '-configuration', 'Release',
                 '-destination', 'platform=macOS,arch=arm64', '-derivedDataPath', tmp/'derived',
                 'ARCHS=arm64', 'ONLY_ACTIVE_ARCH=YES', 'ENABLE_DEBUG_DYLIB=NO',
                 'SWIFT_OPTIMIZATION_LEVEL=-Osize', 'GCC_OPTIMIZATION_LEVEL=s',
                 'DEBUG_INFORMATION_FORMAT=dwarf-with-dsym', 'DEAD_CODE_STRIPPING=YES',
                 f'SPLIT_DEBUG_INFO={symbols}/dart', 'build'])
            products = tmp/'derived/Build/Products/Release'
            app = products/'flex_acceptance.app'
            shutil.copy2(dylib, app/'Contents/Frameworks'/dylib.name)
            publish(dylib.with_suffix('.dylib.dSYM'), symbols/'libflex_dm_test.dylib.dSYM')
            if (tmp/'dm-symbols').exists():
                publish(tmp/'dm-symbols', symbols/'dm-dart')
            for dsym in products.glob('*.dSYM'):
                if prepare_apple_symbols(dsym):
                    publish(dsym, symbols/dsym.name)
            if not (symbols/'FlexRuntime.framework.dSYM').exists():
                shutil.copytree(OUT/'apple/FlexRuntime.xcframework/macos-arm64/dSYMs/FlexRuntime.framework.dSYM',
                                symbols/'FlexRuntime.framework.dSYM')
            strip_apple_app(app, False)
            run(['codesign', '--force', '--sign', '-', app/'Contents/Frameworks'/dylib.name])
            for framework in sorted(app.rglob('*.framework'), key=lambda p: len(p.parts), reverse=True):
                run(['codesign', '--force', '--sign', '-', '--preserve-metadata=identifier,entitlements,flags,runtime', framework])
            run(['codesign', '--force', '--sign', '-', '--preserve-metadata=identifier,entitlements,flags,runtime', app])
            verify_symbols(app/'Contents/MacOS/flex_acceptance', symbols/'flex_acceptance.app.dSYM')
            verify_symbols(app/'Contents/Frameworks'/dylib.name, symbols/'libflex_dm_test.dylib.dSYM')
            run(['codesign', '--verify', '--deep', '--strict', app])
            previous = os.environ.get('FLEX_DM_E2E')
            os.environ['FLEX_DM_E2E'] = '1'
            try:
                capture([app/'Contents/MacOS/flex_acceptance'], ['FLEX_DM_STREAM_PASS', 'FLEX_DM_IDENTITY_PASS', 'FLEX_DM_E2E_PASS'], diagnostics=True)
            finally:
                if previous is None:
                    os.environ.pop('FLEX_DM_E2E', None)
                else:
                    os.environ['FLEX_DM_E2E'] = previous
            publish(app, destination/app.name)
        finally:
            for p, value in saved.items():
                if value is None:
                    remove(p)
                else:
                    p.write_bytes(value)
            remove(APP/'build')
            remove(APP/'.dart_tool/flutter_build')
            for name in ['FlutterInputs.xcfilelist', 'FlutterOutputs.xcfilelist']:
                p = APP/'macos/Flutter/ephemeral'/name
                if p.exists():
                    p.write_text('')


if __name__ == '__main__':
    main()
