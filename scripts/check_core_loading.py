#!/usr/bin/env python3
"""Repeated dlopen shares Core; a separately loaded copy must be rejected by identity."""
import ctypes as c
import pathlib
import shutil
import tempfile

root = pathlib.Path(__file__).resolve().parents[1]
source = root/'build/native/libflex_runtime.dylib'

class Reply(c.Structure):
    _fields_ = [('code', c.c_uint32), ('reserved', c.c_uint32), ('handle', c.c_uint64),
                ('data', c.POINTER(c.c_uint8)), ('length', c.c_uint64)]


def load(path):
    lib = c.CDLL(str(path))
    ident = (c.c_uint8*16)()
    lib.flex_runtime_info.argtypes = [c.POINTER(c.c_uint8)]
    assert lib.flex_runtime_info(ident) == 0
    lib.flex_command.argtypes = [c.POINTER(c.c_uint8), c.c_uint32, c.c_uint64, c.c_void_p,
                                 c.c_uint64, c.POINTER(Reply)]
    lib.flex_reply_release.argtypes = [c.POINTER(Reply)]
    return lib, ident


a, aid = load(source)
b, bid = load(source)
assert bytes(aid) == bytes(bid)
with tempfile.TemporaryDirectory(prefix='flex-loader-') as tmp:
    copy = pathlib.Path(tmp)/'libother_core.dylib'
    shutil.copyfile(source, copy)
    other, oid = load(copy)
    assert bytes(aid) != bytes(oid)
    out = Reply()
    assert other.flex_command(aid, 8, 0, b'null', 4, c.byref(out)) == 19
    other.flex_reply_release(c.byref(out))
    assert a.flex_command(aid, 8, 0, b'null', 4, c.byref(out)) == 0
    a.flex_reply_release(c.byref(out))
print('CORE_LOADING_PASS: same path shares Core; duplicate Core rejected')
