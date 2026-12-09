#!/usr/bin/env python3
import pathlib, subprocess, re
root=pathlib.Path(__file__).resolve().parents[1]
expected=set(re.findall(r'\b(flex_\w+)\(', ''.join(p.read_text() for p in (root/'runtime/include').glob('*.h'))))
for path in (root/'build/apple/FlexRuntime.xcframework').glob('*/FlexRuntime.framework/FlexRuntime'):
    output=subprocess.check_output(['nm','-gU',str(path)],text=True)
    actual={line.split()[-1][1:] for line in output.splitlines() if line.split() and line.split()[-1].startswith('_flex_')}
    if actual!=expected:raise SystemExit(f'{path}: mismatched exports {actual^expected}')
    print('verified release exports:',path)
if (root/'runtime/include/flex_runtime.h').read_bytes()!=(root/'packages/swift/Sources/CFlexRuntime/include/flex_runtime.h').read_bytes():
    raise SystemExit('Swift header differs from authoritative ABI header')
