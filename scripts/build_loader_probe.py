#!/usr/bin/env python3
"""Build a tiny isolated dex for the Android JNI registration failure test."""
import os, pathlib, subprocess
from build_support import temporary
root = pathlib.Path(__file__).resolve().parents[1]
sdk = pathlib.Path(os.environ.get('ANDROID_HOME', str(pathlib.Path.home()/'Library/Android/sdk')))
version = os.environ.get('ANDROID_BUILD_TOOLS', '35.0.0')
dest = root/'tests/acceptance/android/app/src/main/assets'
dest.mkdir(parents=True, exist_ok=True)
with temporary('loader-probe') as out:
    subprocess.run(['javac', '--release', '8', '-Xlint:-options', '-d', str(out), str(root/'tests/fixtures/android/LoaderProbe.java')], check=True)
    subprocess.run([str(sdk/'build-tools'/version/'d8'), '--min-api', '26', '--output', str(out), str(out/'dev/flex/probe/LoaderProbe.class')], check=True)
    (dest/'loader-probe.dex').write_bytes((out/'classes.dex').read_bytes())
