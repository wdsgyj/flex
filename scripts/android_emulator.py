#!/usr/bin/env python3
"""Run Android acceptance on a temporary arm64 AVD, always remove its data."""
import argparse, contextlib, os, pathlib, subprocess, sys, tempfile, time
from build_support import ROOT

@contextlib.contextmanager
def emulator():
    """Yield the dedicated device serial; boot and data always belong to this scope."""
    sdk=pathlib.Path(os.environ.get('ANDROID_HOME',str(pathlib.Path.home()/'Library/Android/sdk')))
    adb=[str(sdk/'platform-tools/adb'),'-s','emulator-5580']
    # Avoid taking ownership of somebody else's emulator.
    devices=subprocess.check_output([sdk/'platform-tools/adb','devices'],text=True)
    if 'emulator-5580\t' in devices:raise RuntimeError('Emulator port 5580 is in use')
    with tempfile.TemporaryDirectory(prefix='flex-acceptance-avd-') as tmp:
        base=pathlib.Path(tmp)
        env=dict(os.environ)
        for name,folder in [('ANDROID_AVD_HOME','avds'),('ANDROID_USER_HOME','user'),('ANDROID_EMULATOR_HOME','emu')]:
            (base/folder).mkdir();env[name]=str(base/folder)
        subprocess.run([sdk/'cmdline-tools/latest/bin/avdmanager','create','avd','--name','flex_acceptance','--package','system-images;android-36;google_apis_playstore;arm64-v8a','--path',base/'device.avd','--device','pixel_6'],input='no\n',text=True,env=env,check=True,stdout=subprocess.DEVNULL)
        emu=subprocess.Popen([sdk/'emulator/emulator','-avd','flex_acceptance','-port','5580','-no-window','-no-audio','-no-boot-anim','-no-snapshot','-memory','2048','-gpu','swiftshader_indirect','-no-metrics'],env=env,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        try:
            deadline=time.monotonic()+240
            while time.monotonic()<deadline:
                if emu.poll() is not None:raise RuntimeError('Emulator exited')
                state=subprocess.run(adb+['shell','getprop','sys.boot_completed'],capture_output=True,text=True,timeout=10)
                if state.stdout.strip()=='1':break
                time.sleep(2)
            else:raise RuntimeError('Emulator boot timeout')
            print('arm64 API36 emulator ready',flush=True)
            yield 'emulator-5580'
        finally:
            try:subprocess.run(adb+['emu','kill'],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,timeout=10)
            except subprocess.TimeoutExpired:pass
            try:emu.wait(timeout=15)
            except subprocess.TimeoutExpired:emu.kill();emu.wait()
def main():
    parser=argparse.ArgumentParser();parser.add_argument('--runs',type=int,default=1);args=parser.parse_args()
    if not 1<=args.runs<=10:parser.error('--runs must be 1..10')
    with emulator() as device:
        subprocess.run([sys.executable,ROOT/'scripts/check_android_jni.py','--device',device],check=True)
        subprocess.run([sys.executable,ROOT/'scripts/smoke_data.py','android','--device',device],check=True)
        for attempt in range(args.runs):
            print(f'Android cold start {attempt+1}/{args.runs}',flush=True)
            subprocess.run([sys.executable,ROOT/'scripts/smoke_app.py','android','--device',device],check=True)
if __name__=='__main__':main()
