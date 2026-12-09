#!/usr/bin/env python3
"""Package verified local SDKs and matching symbols; never publish externally.
Archive bytes are deterministic for identical inputs (timestamps/uid/gid/order normalized).
"""
import argparse, gzip, hashlib, json, os, pathlib, shutil, subprocess, tarfile
from build_support import ROOT, OUT, temporary, latest_outputs, build_lock, check_format
VERSION='1.0.0'

def file_table(root):
    rows={}
    for p in sorted(root.rglob('*')):
        name=p.relative_to(root).as_posix()
        if name=='manifest.json':continue
        if p.is_symlink():rows[name]={'link':os.readlink(p)}
        elif p.is_file():rows[name]={'bytes':p.stat().st_size,'sha256':hashlib.sha256(p.read_bytes()).hexdigest()}
    return rows

def archive(source,destination):
    with destination.open('wb') as raw,gzip.GzipFile(filename='',fileobj=raw,mode='wb',mtime=0,compresslevel=9) as gz,tarfile.open(fileobj=gz,mode='w',format=tarfile.PAX_FORMAT) as tar:
        for path in sorted(source.rglob('*')):
            info=tar.gettarinfo(str(path),arcname=path.relative_to(source).as_posix())
            info.uid=info.gid=info.mtime=0;info.uname=info.gname='';info.pax_headers={}
            info.mode=0o755 if info.isdir() or info.issym() or (path.stat().st_mode&0o111) else 0o644
            if info.isfile():
                with path.open('rb') as f:tar.addfile(info,f)
            else:tar.addfile(info)

def verify(path):
    with temporary('verify-release') as tmp:
        with tarfile.open(path) as tar:tar.extractall(tmp,filter='data')
        manifest=json.loads((tmp/'manifest.json').read_text())
        assert manifest['version']==VERSION
        assert file_table(tmp)==manifest['files'],'Release missing, changed or extra files'
        assert not any(p.name in {'target','Pods','.dart_tool','.build','build'} for p in tmp.rglob('*'))
        assert (tmp/'dart/lib/flex.dart').is_file()
        if 'apple' in manifest['platforms']:
            assert (tmp/'swift/FlexRuntime.xcframework/Info.plist').is_file()
            assert 'binaryTarget' in (tmp/'swift/Package.swift').read_text()
        if 'android' in manifest['platforms']:
            assert (tmp/'android/flex-runtime.aar').is_file()
            assert (tmp/'symbols/android/arm64-v8a/libflex_runtime.so').is_file()
    checksum=path.with_suffix(path.suffix+'.sha256')
    if checksum.exists():assert checksum.read_text().split()[0]==hashlib.sha256(path.read_bytes()).hexdigest()
    print('RELEASE_VERIFY_PASS',path.name,flush=True)

def notices(destination):
    destination.mkdir()
    shutil.copy2(ROOT/'third_party/dependencies.json',destination/'dependencies.json')
    license_manifest=json.loads((ROOT/'third_party/licenses/manifest.json').read_text())
    for name,entry in license_manifest.items():
        assert hashlib.sha256((ROOT/'third_party/licenses'/name).read_bytes()).hexdigest()==entry['sha256']
    metadata=json.loads(subprocess.check_output(['cargo','metadata','--locked','--format-version','1'],cwd=ROOT))
    # Cargo's target-independent closure is conservative; it includes build tools
    # and unsupported-target dependencies so their provenance remains available.
    apache=next(pathlib.Path(p['manifest_path']).parent/'LICENSE-APACHE' for p in metadata['packages'] if p['name']=='serde')
    shutil.copy2(apache,destination/'Apache-2.0.txt')
    for p in metadata['packages']:
        if not p['source']:continue
        folder=pathlib.Path(p['manifest_path']).parent
        target=destination/(p['name']+'-'+p['version']);target.mkdir()
        sources=[f for f in folder.iterdir() if f.is_file() and f.name.lower().startswith(('license','licence','notice','copying','copyright'))]
        if not sources:
            # Some published proc-macro crates omit a license file. Retain their
            # original metadata/source copyright notice rather than invent one.
            sources=[folder/'Cargo.toml']+list(folder.glob('src/lib.rs'))
        for f in sources:shutil.copy2(f,target/f.name)
        (target/'provenance.json').write_text(json.dumps({k:p.get(k) for k in ['name','version','license','repository','authors']},indent=2)+'\n')
    config=json.loads((ROOT/'packages/dart/.dart_tool/package_config.json').read_text())
    ffi=next(p for p in config['packages'] if p['name']=='ffi')
    from urllib.parse import urlparse,unquote
    uri=urlparse(ffi['rootUri'])
    source=pathlib.Path(unquote(uri.path)) if uri.scheme=='file' else (ROOT/'packages/dart/.dart_tool'/ffi['rootUri']).resolve()
    shutil.copy2(source/'LICENSE',destination/'dart-ffi-LICENSE')
    for license_file in (ROOT/'third_party/licenses').iterdir():
        shutil.copy2(license_file,destination/license_file.name)
    (destination/'README.txt').write_text('Third-party notices only. No additional license grant for project source is implied.\nFlutter and the official FlexBuffers Python implementation are test-only and are not shipped in this SDK.\n')

def build(platforms):
    check_format('dart','rust',*(['swift'] if 'apple' in platforms else []),*(['kotlin'] if 'android' in platforms else []))
    with build_lock('release'),build_lock('apple'),build_lock('android'),latest_outputs(['release']) as staged,temporary('sdk-package') as package:
        subprocess.run(['dart','pub','get','--enforce-lockfile'],cwd=ROOT/'packages/dart',env={**os.environ,'PUB_HOSTED_URL':'https://pub.dev'},check=True)
        for platform in platforms:
            subprocess.run(['python3',ROOT/'scripts/check_artifacts.py',platform],check=True)
        subprocess.run(['python3',ROOT/'scripts/check_abi.py'],check=True)
        shutil.copytree(ROOT/'packages/dart/lib',package/'dart/lib')
        for name in ['pubspec.yaml','pubspec.lock','README.md']:shutil.copy2(ROOT/'packages/dart'/name,package/'dart'/name)
        if 'apple' in platforms:
            shutil.copytree(OUT/'apple/FlexRuntime.xcframework',package/'swift/FlexRuntime.xcframework',symlinks=True)
            shutil.copytree(ROOT/'packages/swift/Sources/FlexBootstrap',package/'swift/Sources/FlexBootstrap')
            (package/'swift/Package.swift').write_text('// swift-tools-version: 6.0\nimport PackageDescription\nlet package = Package(name: "FlexBootstrap", platforms: [.macOS(.v12), .iOS(.v15)], products: [.library(name: "FlexBootstrap", targets: ["FlexBootstrap"])], targets: [\n.binaryTarget(name: "FlexRuntime", path: "FlexRuntime.xcframework"),\n.target(name: "FlexBootstrap", dependencies: ["FlexRuntime"])\n])\n')
            subprocess.run(['swift','format','format','--configuration',ROOT/'.swift-format','--in-place',package/'swift/Package.swift'],check=True)
            shutil.copytree(OUT/'native',package/'native',symlinks=True)
        if 'android' in platforms:
            (package/'android').mkdir();shutil.copy2(OUT/'android/flex-runtime.aar',package/'android/flex-runtime.aar')
            shutil.copytree(OUT/'symbols/android',package/'symbols/android')
        shutil.copytree(ROOT/'config',package/'config')
        docs=package/'docs';docs.mkdir()
        for name in [p.name for p in (ROOT/'docs').glob('*.md')]:
            text=(ROOT/'docs'/name).read_text().replace('../runtime/include/','../include/').replace('../third_party/dependencies.json','../notices/dependencies.json').replace('[runtime](../runtime/src/registry/mod.rs)','源码仓库的 `runtime/src/registry/mod.rs`')
            (docs/name).write_text(text)
        (package/'include').mkdir()
        for header in (ROOT/'runtime/include').glob('*.h'):shutil.copy2(header,package/'include')
        shutil.copy2(ROOT/'tests/fixtures/abi.json',package/'abi.json')
        notices(package/'notices')
        manifest={'version':VERSION,'platforms':platforms,'abi':1,'rpc_major':1,'discovery_major':1,'files':file_table(package)}
        (package/'manifest.json').write_text(json.dumps(manifest,indent=2,sort_keys=True)+'\n')
        output=staged/'release'/f'flex-{VERSION}.tar.gz'
        archive(package,output)
        output.with_suffix('.gz.sha256').write_text(hashlib.sha256(output.read_bytes()).hexdigest()+'  '+output.name+'\n')
        verify(output)
        if 'apple' in platforms:
            consumer=package/'swift-consumer';(consumer/'Sources/Consumer').mkdir(parents=True)
            (consumer/'Package.swift').write_text('// swift-tools-version: 6.0\nimport PackageDescription\nlet package = Package(name: "Consumer", platforms: [.macOS(.v12)], dependencies: [.package(path: "../swift")], targets: [.executableTarget(name: "Consumer", dependencies: [.product(name: "FlexBootstrap", package: "swift")])])\n')
            (consumer/'Sources/Consumer/main.swift').write_text('import FlexBootstrap\nlet flex=try Flex()\nlet map=try flex.buildMap { try $0.putInt64("n",42) }\nlet n=try map.getInt64("n")\nprecondition(n==42)\nprint("SWIFT_RELEASE_CONSUMER_PASS")\n')
            subprocess.run(['swift','format','format','--configuration',ROOT/'.swift-format','--in-place',consumer/'Package.swift',consumer/'Sources/Consumer/main.swift'],check=True)
            env=dict(os.environ,SWIFTPM_MODULECACHE_OVERRIDE=str(package/'module-cache'))
            subprocess.run(['swift','run','--package-path',consumer,'--scratch-path',package/'swift-cache','-c','release','Consumer'],env=env,check=True)
        with temporary('dart-consumer') as consumer:
            (consumer/'pubspec.yaml').write_text('name: flex_release_consumer\nenvironment:\n  sdk: ">=3.9.0 <4.0.0"\ndependencies:\n  flex_bootstrap:\n    path: '+str(package/'dart')+'\n')
            (consumer/'main.dart').write_text("import 'package:flex_bootstrap/flex.dart';\nvoid main(List<String> args) { if(args.isNotEmpty) { final f=Flex(libraryPath: args[0]); final m=f.buildMap((b)=>b.putInt64('n',42)); if(m.getInt64('n')!=42) throw StateError('Data'); } print('DART_RELEASE_CONSUMER_PASS'); }\n")
            subprocess.run(['dart','pub','get','--offline'],cwd=consumer,env={**os.environ,'PUB_HOSTED_URL':'https://pub.dev'},check=True)
            subprocess.run(['dart','format',consumer/'main.dart'],check=True)
            subprocess.run(['dart','analyze'],cwd=consumer,check=True)
            subprocess.run(['dart','compile','exe','main.dart','-o','consumer'],cwd=consumer,check=True)
            subprocess.run([consumer/'consumer',*([package/'native/libflex_runtime.dylib'] if 'apple' in platforms else [])],check=True)
    print('Latest local release:',OUT/'release',flush=True)
if __name__=='__main__':
    p=argparse.ArgumentParser();p.add_argument('--platform',choices=['all','apple','android'],default='all');p.add_argument('--verify',type=pathlib.Path);a=p.parse_args()
    if a.verify:verify(a.verify)
    else:build(['apple','android'] if a.platform=='all' else [a.platform])
