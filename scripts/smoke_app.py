#!/usr/bin/env python3
"""Run only the acceptance App and capture its markers; nonzero on timeout/failure."""
import argparse, os, pathlib, re, selectors, subprocess, time
from collections import deque

ROOT = pathlib.Path(__file__).resolve().parents[1]

def run(args):
    subprocess.run(list(map(str, args)), check=True)

def capture(command, required, launch=None, companion=None, diagnostics=False):
    env = dict(os.environ, NSUnbufferedIO='YES', SIMCTL_CHILD_NSUnbufferedIO='YES')
    process = subprocess.Popen(list(map(str, command)), stdout=subprocess.PIPE,
                               stderr=subprocess.STDOUT, env=env)
    processes = [process]
    poll = selectors.DefaultSelector()
    poll.register(process.stdout, selectors.EVENT_READ)
    found = set()
    pending = {process.stdout: b''}
    recent = deque(maxlen=20)
    if companion:
        extra = subprocess.Popen(list(map(str, companion)), stdout=subprocess.PIPE, stderr=subprocess.STDOUT, env=env)
        processes.append(extra)
        poll.register(extra.stdout, selectors.EVENT_READ)
        pending[extra.stdout] = b''
    try:
        if launch:
            launch()
        end = time.monotonic()+90
        while time.monotonic() < end:
            for key, _ in poll.select(timeout=0.25):
                chunk = os.read(key.fileobj.fileno(), 65536)
                if not chunk:
                    poll.unregister(key.fileobj)
                    continue
                pending[key.fileobj] += chunk
                while b'\n' in pending[key.fileobj]:
                    line, pending[key.fileobj] = pending[key.fileobj].split(b'\n', 1)
                    line = line.decode(errors='replace')
                    if diagnostics:
                        recent.append(line)
                    # Never collect unrelated device logs or full resource snapshots.
                    if not re.search(r'FLEX_[A-Z]+', line):
                        continue
                    marker = line[line.index('FLEX_'):]
                    marker = marker.split(' {')[0]
                    print(marker, flush=True)
                    if 'FAIL' in marker:
                        raise RuntimeError(marker)
                    for expected in required:
                        if expected in marker:
                            found.add(expected)
                if found == set(required):
                    return
                if all(p.poll() is not None for p in processes) and not poll.get_map():
                    break
        raise RuntimeError(f'App did not pass: missing {set(required)-found}')
    except Exception:
        if diagnostics:
            print('\n'.join(recent), flush=True)
        raise
    finally:
        poll.close()
        for process in reversed(processes):
            if process.poll() is None:
                process.terminate()
                try: process.wait(timeout=5)
                except subprocess.TimeoutExpired: process.kill(); process.wait()

def main():
    p = argparse.ArgumentParser()
    p.add_argument('platform', choices=['macos', 'ios', 'android'])
    p.add_argument('--device', default='booted')
    p.add_argument('--app', type=pathlib.Path)
    a = p.parse_args()
    required = ['FLEX_STREAM_PASS', 'FLEX_DART_DEBUG_PASS', 'FLEX_KOTLIN_DEBUG_PASS' if a.platform=='android' else 'FLEX_SWIFT_DEBUG_PASS', 'FLEX_DART_RPC_PASS', 'FLEX_KOTLIN_RPC_PASS' if a.platform=='android' else 'FLEX_SWIFT_RPC_PASS', 'FLEX_DART_DATA_PASS', 'FLEX_KOTLIN_DATA_PASS' if a.platform=='android' else 'FLEX_SWIFT_DATA_PASS', 'FLEX_MULTI_ENGINE_PASS', f'FLEX_ACCEPTANCE_PASS {a.platform}']
    if a.platform=='android':required += ['FLEX_KOTLIN_STREAM_PASS', 'FLEX_KOTLIN_RESOURCES_PASS', 'FLEX_KOTLIN_COROUTINES_PASS', 'FLEX_SHARED_UPGRADE_PASS']
    if a.platform!='ios':required.append('FLEX_REMOTE_RPC_PASS')
    if a.platform == 'macos':
        app = a.app or ROOT/'build/apps/macos/flex_acceptance.app'
        capture([app/'Contents/MacOS/flex_acceptance'], required)
    elif a.platform == 'ios':
        app = a.app or ROOT/'build/apps/ios-sim/Runner.app'
        bundle = 'dev.flex.flexAcceptance'
        run(['xcrun', 'simctl', 'install', a.device, app])
        try:
            capture(['xcrun', 'simctl', 'spawn', a.device, 'log', 'stream', '--style', 'compact',
                     '--level', 'debug', '--predicate', '(process == "Runner") AND (eventMessage CONTAINS "FLEX_")'], required,
                    companion=['xcrun', 'simctl', 'launch', '--console', '--terminate-running-process', a.device, bundle])
        finally:
            subprocess.run(['xcrun', 'simctl', 'terminate', a.device, bundle], check=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    else:
        sdk = pathlib.Path(os.environ.get('ANDROID_HOME', str(pathlib.Path.home()/'Library/Android/sdk')))
        adb = [sdk/'platform-tools/adb']
        if a.device != 'booted': adb += ['-s', a.device]
        app = a.app or ROOT/'build/apps/android/app-release.apk'
        bundle = 'dev.flex.flex_acceptance'
        run(adb+['install', '-r', app])
        run(adb+['shell', 'am', 'force-stop', bundle])
        required += ['FLEX_SOCKET_PASS abstract', 'FLEX_SOCKET_PASS pathname',
                     'FLEX_ANDROID_SOCKET_ACCEPTANCE_PASS', 'FLEX_ANDROID_LOADER_ACCEPTANCE_PASS']
        try:
            capture(adb+['logcat', '-T', '1', '-s', 'FlexAcceptance:I', 'flutter:I'], required,
                    launch=lambda: run(adb+['shell', 'am', 'start', '-n', bundle+'/.MainActivity']))
        except Exception:
            # This is a dedicated acceptance App; print its failure stack without
            # creating a log archive or collecting unrelated device output.
            subprocess.run(adb+['logcat','-d','-t','300','-s','FlexAcceptance:E','flutter:E','AndroidRuntime:E'],check=False)
            raise
        finally:
            run(adb+['shell', 'am', 'force-stop', bundle])

if __name__ == '__main__': main()
