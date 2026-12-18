#!/usr/bin/env python3
"""Run the production JNI notifier's thread lifetime and exception cases on ART."""
import argparse
import json
import os
import pathlib
import shlex
import shutil
import subprocess
import zipfile

from build_support import ROOT, temporary, app_build_lock, check_format
from benchmark_mobile import default_android_device


def run(command, **kwargs):
    return subprocess.run(list(map(str, command)), check=True, **kwargs)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--device')
    args = parser.parse_args()
    check_format('rust')
    sdk = pathlib.Path(os.environ.get('ANDROID_HOME', str(pathlib.Path.home()/'Library/Android/sdk')))
    ndk = pathlib.Path(os.environ.get('ANDROID_NDK_HOME', str(sdk/'ndk/27.3.13750724')))
    tools = ndk/'toolchains/llvm/prebuilt/darwin-x86_64/bin'
    build_tools = max((p for p in (sdk/'build-tools').iterdir()
                       if p.is_dir() and all(part.isdigit() for part in p.name.split('.'))),
                      key=lambda p: tuple(map(int, p.name.split('.'))))
    java = pathlib.Path(subprocess.check_output(['/usr/libexec/java_home', '-v', '17'], text=True).strip())
    adb = [sdk/'platform-tools/adb', '-s', args.device or default_android_device()]
    if subprocess.check_output(adb+['shell', 'getprop', 'ro.product.cpu.abi'], text=True).strip() != 'arm64-v8a':
        parser.error('Requires Android arm64')
    with temporary('jni-lifetime') as tmp:
        (tmp/'Cargo.toml').write_text(f'''[package]
name="jni-lifetime"
version="0.0.0"
edition="2024"
[workspace]
[lib]
crate-type=["cdylib"]
path={json.dumps(str(ROOT/'tests/android/jni_lifetime.rs'))}
[dependencies]
jni="=0.21.1"
[profile.release]
lto="fat"
opt-level="z"
codegen-units=1
''')
        shutil.copy2(ROOT/'Cargo.lock', tmp/'Cargo.lock')
        env = {**os.environ, 'CARGO_TARGET_DIR': str(tmp/'target'),
               'CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER': str(tools/'aarch64-linux-android26-clang'),
               'RUSTFLAGS': '-C link-arg=-Wl,-z,max-page-size=16384', 'JAVA_HOME': str(java)}
        run(['cargo', 'build', '--offline', '--release', '--target', 'aarch64-linux-android',
             '--manifest-path', tmp/'Cargo.toml'], env=env)
        library = tmp/'target/aarch64-linux-android/release/libjni_lifetime.so'
        run([tools/'llvm-strip', '--strip-unneeded', library])
        classes = tmp/'classes'
        classes.mkdir()
        run([java/'bin/javac', '--release', '8', '-d', classes, ROOT/'tests/android/NativeBridge.java'])
        dex = tmp/'dex'
        dex.mkdir()
        run([build_tools/'d8', '--release', '--min-api', '26', '--output', dex, *classes.rglob('*.class')], env=env)
        jar = tmp/'probe.jar'
        with zipfile.ZipFile(jar, 'w') as archive:
            archive.write(dex/'classes.dex', 'classes.dex')
        with app_build_lock():
            destination = f'/data/local/tmp/flex-jni-lifetime-{os.getpid()}'
            try:
                run(adb+['shell', 'mkdir', '-p', destination])
                run(adb+['push', library, jar, destination+'/'])
                command = ['env', f'CLASSPATH={destination}/probe.jar', '/system/bin/app_process64',
                           '/system/bin', 'dev.flex.runtime.NativeBridge', f'{destination}/libjni_lifetime.so']
                output = subprocess.check_output(adb+['shell', shlex.join(command)], text=True, timeout=90)
                print(output, end='')
                if 'JNI_LIFETIME_PASS callbacks=60037' not in output:
                    raise RuntimeError('Missing lifecycle acceptance result')
            finally:
                run(adb+['shell', 'rm', '-rf', destination])


if __name__ == '__main__':
    main()
