#!/usr/bin/env python3
"""Record licenses and lockfile checksums; source is cargo metadata, not guesses."""
import subprocess,json,pathlib,tomllib,sys,re
from check_data_interop import UPSTREAM
r=pathlib.Path(__file__).resolve().parents[1]
d=json.loads(subprocess.check_output(['cargo','metadata','--locked','--format-version','1'],cwd=r))
checks={p['name']+'@'+p['version']:p.get('checksum') for p in tomllib.loads((r/'Cargo.lock').read_text())['package']}
items=[{'name':p['name'],'version':p['version'],'license':p['license'],'source':p['source'],'checksum':checks.get(p['name']+'@'+p['version'])} for p in d['packages'] if p['source']]
coroutines=re.search(r'api\("org.jetbrains.kotlinx:kotlinx-coroutines-android:([^"]+)"\)',(r/'packages/kotlin/build.gradle.kts').read_text()).group(1)
serialized=json.dumps({'kotlin':{'coroutines':{'version':coroutines,'modules':['kotlinx-coroutines-android','kotlinx-coroutines-core-jvm'],'license':'Apache-2.0','repository':'https://github.com/Kotlin/kotlinx.coroutines','tag':coroutines}},'toolchain':'1.100.1','upstream':{'name':'flexbuffers','version':'25.12.19','license':'Apache-2.0','repository':'https://github.com/google/flatbuffers','tag':'v25.12.19','integrated':False,'usage':'format reference; independently implemented Core subset','interop_test_only':UPSTREAM},'packages':items},indent=2)+'\n'
if '--check' in sys.argv:
    assert (r/'third_party/dependencies.json').read_text()==serialized, 'Run scripts/dependency_manifest.py to update locked licenses'
else:
    (r/'third_party/dependencies.json').write_text(serialized)
assert all(p['license'] for p in items)
print('Recorded',len(items),'locked dependency licenses')
