#!/usr/bin/env python3
"""DM root attached to ART for its lifetime; actual Kotlin and independent Flutter VM RPC.
Uses an existing DM SDK without modifying it. Keeps the latest stripped APK and symbols.
"""
import argparse
import os
import pathlib
import shutil
import subprocess

from build_support import ROOT, OUT, app_build_lock, temporary, latest_outputs, remove, publish, check_format
from build_acceptance import APP
from benchmark_mobile import default_android_device
from smoke_app import capture


def run(command, cwd=ROOT, **kwargs):
    subprocess.run(list(map(str, command)), cwd=cwd, check=True,
                   env={**os.environ, 'PUB_HOSTED_URL': 'https://pub.dev'}, **kwargs)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--dm-sdk', type=pathlib.Path, required=True)
    parser.add_argument('--device')
    args = parser.parse_args()
    sdk = args.dm_sdk.expanduser().resolve()
    for name in ['bin/dart', 'bin/dmr', 'include/internal/dm_session.h',
                 'runtimes/android-arm64/release/libdm_runtime.a']:
        if not (sdk/name).is_file(): parser.error(f'Missing SDK file: {sdk/name}')
    check_format('dart', 'kotlin', 'rust')
    android = pathlib.Path(os.environ.get('ANDROID_HOME', str(pathlib.Path.home()/'Library/Android/sdk')))
    ndk = pathlib.Path(os.environ.get('ANDROID_NDK_HOME', str(android/'ndk/27.3.13750724')))
    tools = ndk/'toolchains/llvm/prebuilt/darwin-x86_64/bin'
    adb = [android/'platform-tools/adb', '-s', args.device or default_android_device()]
    bundle = 'dev.flex.flex_acceptance'
    jni = APP/'android/app/src/main/jniLibs/arm64-v8a/libflex_dm_test.so'
    with app_build_lock(), temporary('dm-android') as tmp, latest_outputs(['apps/dm-android']) as staged:
        if jni.exists(): parser.error(f'Remove previous test injection first: {jni}')
        target = staged/'apps/dm-android'
        symbols = target/'symbols'
        symbols.mkdir()
        try:
            run([sdk/'bin/dart', 'pub', 'get', '--enforce-lockfile'], ROOT/'tests/dm')
            run([sdk/'bin/dart', 'analyze'], ROOT/'tests/dm')
            run([sdk/'bin/dmr', 'build', '-C', ROOT/'tests/dm', '-target', 'android-arm64',
                 '-mode', 'release', '-buildmode', 'c-archive', '-no-obfuscate',
                 '-debug-info', symbols/'dm-dart', '-o', tmp/'dm'])
            archives = list((tmp/'dm').glob('*.a'))
            assert len(archives) == 1, archives
            exports = tmp/'exports.map'
            exports.write_text('{ global: JNI_OnLoad; flex_dm_test_start; flex_dm_test_status; flex_dm_test_error; local: *; };\n')
            native = symbols/'libflex_dm_test.so'
            run([tools/'aarch64-linux-android26-clang++', '-std=c++17', '-Oz', '-g',
                 '-shared', '-fPIC', '-nostdlib++', '-fno-exceptions', '-fno-rtti', '-I', sdk/'include', ROOT/'tests/dm/host.cc',
                 archives[0], '-Wl,--version-script='+str(exports), '-Wl,--gc-sections',
                 '-Wl,-z,max-page-size=16384', '-Wl,--build-id=sha1', '-Wl,-z,defs',
                 '-ldl', '-llog', '-lm', '-lunwind', '-landroid', '-lz', '-o', native])
            actual = {line.split()[-1] for line in subprocess.check_output(
                [tools/'llvm-nm', '--dynamic', '--defined-only', native], text=True).splitlines() if line.split()}
            assert actual == {'JNI_OnLoad', 'flex_dm_test_start', 'flex_dm_test_status', 'flex_dm_test_error'}, actual
            jni.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(native, jni)
            run([tools/'llvm-strip', '--strip-unneeded', jni])
            run(['python3', 'scripts/build_loader_probe.py'])
            run(['flutter', 'pub', 'get', '--enforce-lockfile'], APP)
            run(['flutter', 'analyze'], APP)
            run(['flutter', 'build', 'apk', '--release', '--target-platform', 'android-arm64',
                 '--split-debug-info='+str(symbols/'flutter-dart'), '--dart-define=flex.dmE2E=true'], APP)
            publish(APP/'build/app/outputs/mapping/release/mapping.txt', symbols/'mapping.txt')
            shutil.copytree(OUT/'symbols/android', symbols/'core')
            apk = APP/'build/app/outputs/flutter-apk/app-release.apk'
            run(adb+['install', '-r', apk])
            run(adb+['shell', 'am', 'force-stop', bundle])
            run(adb+['logcat', '-c'])
            try:
                capture(adb+['logcat', '-v', 'brief', '-s', 'FlexAcceptance:I', 'flutter:I', 'AndroidRuntime:E'],
                        ['FLEX_DM_JNI_PASS', 'FLEX_DM_STREAM_PASS', 'FLEX_DM_IDENTITY_PASS', 'FLEX_DM_E2E_PASS'],
                        launch=lambda: run(adb+['shell', 'am', 'start', '-n', bundle+'/.MainActivity',
                                               '--ez', 'flexDmE2E', 'true']), diagnostics=True)
            finally:
                run(adb+['shell', 'am', 'force-stop', bundle])
                run(adb+['uninstall', bundle])
            publish(apk, target/'app-release.apk')
        finally:
            remove(jni)
            # Leave any preexisting, unrelated JNI inputs intact.
            for folder in [jni.parent, jni.parent.parent]:
                if folder.exists() and not any(folder.iterdir()): folder.rmdir()
            remove(APP/'build')
            remove(APP/'android/.gradle')
            remove(APP/'android/.kotlin')
            remove(APP/'.dart_tool/flutter_build')
            remove(APP/'android/app/src/main/assets/loader-probe.dex')
    print('DM_ANDROID_ACCEPTANCE_PASS', flush=True)


if __name__ == '__main__': main()
