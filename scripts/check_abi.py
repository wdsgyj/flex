#!/usr/bin/env python3
"""Check the current C/Rust/binding contract; historical ABI snapshots are not kept."""
import json
import re
import subprocess
import tomllib

from build_support import ROOT, temporary


def validate():
    contract = json.loads((ROOT/'tests/fixtures/abi.json').read_text())
    header = (ROOT/'runtime/include/flex_runtime.h').read_text()
    assert (ROOT/'packages/swift/Sources/CFlexRuntime/include/flex_runtime.h').read_text() == header
    exports = set(re.findall(r'\b(flex_\w+)\(', header))
    declarations = []
    for source in (ROOT/'runtime/src').rglob('*.rs'):
        declarations += re.findall(r'pub (?:unsafe )?extern "C" fn (flex_\w+)\(', source.read_text())
        declarations += re.findall(r'(?:scalar_builder|numeric_builder)!\(\s*(flex_\w+)', source.read_text())
    assert len(declarations) == len(set(declarations)), 'duplicate C exports'
    assert set(declarations) == exports, f'C/Rust exports differ: {set(declarations) ^ exports}'
    assert not any(re.search(r'_v\d+(?:_|$)', name) for name in exports)
    for platform, prefix, extra in [('apple', '_', set()), ('android', '', {'JNI_OnLoad'})]:
        actual = set((ROOT/f'runtime/platform/{platform}/exports.txt').read_text().splitlines())
        assert actual == {prefix+name for name in exports} | extra, f'{platform}: stale exports'
    assert tomllib.loads((ROOT/'runtime/Cargo.toml').read_text())['package']['version'] == contract['release']
    assert f"version: {contract['release']}\n" in (ROOT/'packages/dart/pubspec.yaml').read_text()
    assert f'version = "{contract["release"]}"' in (ROOT/'packages/kotlin/build.gradle.kts').read_text()
    structs = set(re.findall(r'typedef struct (\w+)', header))
    assert structs == set(contract['layouts_arm64']), 'layout coverage differs from current header'
    checks = ['#include <stddef.h>', '#include "flex_runtime.h"']
    for name, layout in contract['layouts_arm64'].items():
        checks += [f'_Static_assert(sizeof({name})=={layout["size"]},"{name} size");',
                   f'_Static_assert(_Alignof({name})=={layout["align"]},"{name} alignment");']
        checks += [f'_Static_assert(offsetof({name},{field})=={offset},"{name}.{field}");'
                   for field, offset in layout['offsets'].items()]
    with temporary('abi-layout') as tmp:
        source = tmp/'layout.c'
        source.write_text('\n'.join(checks)+'\n')
        subprocess.run(['cc', '-std=c11', '-Werror', '-fsyntax-only', '-I', str(ROOT/'runtime/include'), str(source)], check=True)
    print(f'ABI_CONTRACT_PASS: {len(exports)} exports, {len(structs)} layouts, current bindings')


if __name__ == '__main__':
    validate()
