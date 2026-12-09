"""Small build helpers: intermediates are scoped and removed even on failure."""
import contextlib
import fcntl
import pathlib
import shutil
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parents[1]
OUT = ROOT/'build'

def check_format(*languages):
    subprocess.run([sys.executable, '-B', str(ROOT/'scripts/format.py'), '--check',
                    *[flag for language in languages for flag in ['--language', language]]],
                   cwd=ROOT, check=True)

@contextlib.contextmanager
def temporary(name):
    base = OUT/'.tmp'
    base.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=name+'-', dir=base) as directory:
        yield pathlib.Path(directory)

@contextlib.contextmanager
def build_lock(name):
    OUT.mkdir(exist_ok=True)
    with (OUT/f'.{name}-build.lock').open('w') as file:
        fcntl.flock(file, fcntl.LOCK_EX)
        yield

def app_build_lock():
    # Flutter uses one shared build directory; serialize its platform builds.
    return build_lock('app')

@contextlib.contextmanager
def latest_outputs(paths, destination=OUT):
    """Replace complete artifact/symbol sets after successful build and checks."""
    with temporary('release') as staging:
        for path in paths:
            (staging/path).mkdir(parents=True, exist_ok=True)
        yield staging
        for path in paths:
            publish(staging/path, destination/path)

def remove(path):
    if path.is_symlink() or path.is_file(): path.unlink()
    elif path.exists(): shutil.rmtree(path)

def publish(source, destination):
    destination.parent.mkdir(parents=True, exist_ok=True)
    remove(destination)
    shutil.move(str(source), destination)
