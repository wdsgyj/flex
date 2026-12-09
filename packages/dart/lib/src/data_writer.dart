part of '../flex.dart';

// Offsets, never pointers, survive growth. No writable buffer escapes this file.
final class _WriteBuffer extends Struct {
  @Uint64()
  external int token;
  external Pointer<Uint8> bytes;
  @Uint64()
  external int capacity;
  @Uint64()
  external int metadata;
}

int _uw(int n) => n <= 255
    ? 1
    : n <= 65535
    ? 2
    : n <= 0xffffffff
    ? 4
    : 8;

int _iw(int n) => n >= -128 && n <= 127
    ? 1
    : n >= -32768 && n <= 32767
    ? 2
    : n >= -2147483648 && n <= 2147483647
    ? 4
    : 8;

int _lw(int w) => w == 1
    ? 0
    : w == 2
    ? 1
    : w == 4
    ? 2
    : 3;

final class _WV {
  final int type, bits, width;
  final double floating;

  const _WV(this.type, this.bits, this.width, [this.floating = 0]);

  bool get reference =>
      type != 0 && type != 1 && type != 2 && type != 3 && type != 26;

  bool fits(int slot, int w) =>
      reference ? slot >= bits && _uw(slot - bits) <= w : width <= w;

  int packed(int w) => (type << 2) | _lw(reference ? width : w);
}

final class _WK {
  final int at, length;

  const _WK(this.at, this.length);
}

final class _WE {
  final _WK? key;
  final _WV value;

  const _WE(this.key, this.value);
}

final class _WF {
  final int type;
  final entries = <_WE>[];
  final keys = <String>{};

  _WF(this.type);
}

final class _Writer {
  final _Core core;
  final List<int> limits;
  final _Session session = _Session();
  final frames = <_WF>[];
  final keys = <String, _WK>{};
  final scratch = ByteData(8);
  final Pointer<_WriteBuffer> info = calloc<_WriteBuffer>();
  Uint8List bytes = Uint8List(0);
  ByteData data = ByteData(0);
  int token = 0, size = 0, metadata = 0, work = 0;

  _Writer(this.core, Pointer<Uint8> identity, int kind, int initialCapacity)
    : limits = core.resourceLimits() {
    work = limits[3];
    try {
      if (initialCapacity <= 0) throw const FlexFailure(20);
      if (initialCapacity > limits[0]) throw const FlexFailure(13);
      _check(
        core.writerBegin(1, identity, kind, nullptr, initialCapacity, info),
      );
      token = info.ref.token;
      refresh();
    } catch (_) {
      if (token != 0) core.writerAbort(token);
      calloc.free(info);
      rethrow;
    }
  }

  void refresh() {
    bytes = info.ref.bytes.asTypedList(info.ref.capacity);
    data = ByteData.sublistView(bytes);
  }

  void close() {
    for (final f in frames) {
      f.entries.clear();
      f.keys.clear();
    }
    frames.clear();
    keys.clear();
    bytes = Uint8List(0);
    data = ByteData(0);
    if (token != 0) core.writerAbort(token);
    token = 0;
    calloc.free(info);
  }

  void charge(int n) {
    work -= n;
    if (work < 0) throw const FlexFailure(13);
  }

  void reserve(int end, int meta) {
    if (end > limits[0] || meta > limits[4]) throw const FlexFailure(13);
    if (end <= bytes.length && meta <= info.ref.metadata) return;
    // Drop all aliases before native storage can move.
    bytes = Uint8List(0);
    data = ByteData(0);
    _check(
      core.writerReserve(
        token,
        end,
        meta > info.ref.metadata
            ? (meta * 2).clamp(limits[5], limits[4])
            : info.ref.metadata,
        info,
      ),
    );
    refresh();
  }

  void account(int n) {
    metadata += n;
    reserve(size, metadata);
  }

  void room(int n) {
    charge(n);
    reserve(size + n, metadata);
  }

  void raw(int bits, int w) {
    room(w);
    switch (w) {
      case 1:
        data.setUint8(size, bits);
      case 2:
        data.setUint16(size, bits, Endian.little);
      case 4:
        data.setUint32(size, bits, Endian.little);
      case 8:
        data.setUint64(size, bits, Endian.little);
    }
    size += w;
  }

  void align(int w) {
    final n = (-size) & (w - 1);
    room(n);
    bytes.fillRange(size, size + n, 0);
    size += n;
  }

  void value(_WV v, int w) {
    if (v.reference) {
      raw(size - v.bits, w);
    } else if (v.type == 3) {
      room(w);
      if (w == 4) {
        data.setFloat32(size, v.floating, Endian.little);
      } else {
        data.setFloat64(size, v.floating, Endian.little);
      }
      size += w;
    } else {
      raw(v.bits, w);
    }
  }

  int floatWidth(double x) {
    scratch.setFloat32(0, x, Endian.little);
    return !x.isNaN && scratch.getFloat32(0, Endian.little) == x ? 4 : 8;
  }

  _WF start(int kind) {
    if (frames.length >= limits[1]) throw const FlexFailure(13);
    account(256);
    final f = _WF(kind == 6 ? 9 : 10);
    frames.add(f);
    return f;
  }

  void checkFrame(_WF frame) {
    if (frames.isEmpty || !identical(frames.last, frame))
      throw const FlexFailure(28);
    if (frame.entries.length >= limits[2]) throw const FlexFailure(13);
  }

  _WK? prepare(_WF frame, String? key) {
    checkFrame(frame);
    account(256);
    if (key == null) return null;
    _validate(key, key: true, maxBytes: limits[0]);
    if (!frame.keys.add(key)) throw const FlexFailure(26);
    final pooled = keys[key];
    if (pooled != null) return pooled;
    final encoded = utf8.encode(key);
    account(encoded.length + 64);
    final k = _WK(size, encoded.length);
    room(encoded.length + 1);
    bytes.setRange(size, size + encoded.length, encoded);
    size += encoded.length;
    bytes[size++] = 0;
    keys[key] = k;
    return k;
  }

  _WV blob(List<int> b, bool string) {
    if (b.length > limits[0]) throw const FlexFailure(13);
    final w = _uw(b.length);
    align(w);
    raw(b.length, w);
    final at = size;
    room(b.length + (string ? 1 : 0));
    bytes.setRange(size, size + b.length, b);
    size += b.length;
    if (string) bytes[size++] = 0;
    return _WV(string ? 5 : 25, at, w);
  }

  _WV numbers(List<num> values, bool floating) {
    if (values.length > limits[2]) throw const FlexFailure(13);
    charge(values.length * 4);
    var w = _uw(values.length);
    if (floating && w < 4) w = 4;
    for (final x in values) {
      final v = floating ? floatWidth(x.toDouble()) : _iw(x as int);
      if (v > w) w = v;
    }
    align(w);
    raw(values.length, w);
    final at = size;
    room(values.length * w);
    if (floating) {
      final input = values as List<double>;
      if (w == 4) {
        bytes.buffer.asFloat32List(size, input.length).setAll(0, input);
      } else {
        bytes.buffer.asFloat64List(size, input.length).setAll(0, input);
      }
    } else {
      final input = values as List<int>;
      switch (w) {
        case 1:
          bytes.buffer.asInt8List(size, input.length).setAll(0, input);
        case 2:
          bytes.buffer.asInt16List(size, input.length).setAll(0, input);
        case 4:
          bytes.buffer.asInt32List(size, input.length).setAll(0, input);
        case 8:
          bytes.buffer.asInt64List(size, input.length).setAll(0, input);
      }
    }
    size += values.length * w;
    return _WV(floating ? 13 : 11, at, w);
  }

  _WV vector(List<_WV> values, int type, [_WV? keys]) {
    charge(values.length * 4);
    final prefix = keys == null ? 1 : 3;
    var width = 0;
    for (final w in const [1, 2, 4, 8]) {
      final start = size + ((-size) & (w - 1));
      if (_uw(values.length) > w || (keys != null && !keys.fits(start, w)))
        continue;
      var fits = true;
      for (var i = 0; i < values.length; i++) {
        if (!values[i].fits(start + (prefix + i) * w, w)) {
          fits = false;
          break;
        }
      }
      if (fits) {
        width = w;
        break;
      }
    }
    if (width == 0) throw const FlexFailure(13);
    align(width);
    if (keys != null) {
      value(keys, width);
      raw(keys.width, width);
    }
    raw(values.length, width);
    final at = size;
    for (final v in values) {
      value(v, width);
    }
    if (type == 9 || type == 10) {
      for (final v in values) {
        raw(v.packed(width), 1);
      }
    }
    return _WV(type, at, width);
  }

  int compare(_WE a, _WE b) {
    final x = a.key!, y = b.key!;
    final n = x.length < y.length ? x.length : y.length;
    for (var i = 0; i < n; i++) {
      charge(1);
      final c = bytes[x.at + i] - bytes[y.at + i];
      if (c != 0) return c;
    }
    charge(1);
    return x.length - y.length;
  }

  _WV finish(_WF f) {
    if (frames.isEmpty || !identical(frames.last, f))
      throw const FlexFailure(28);
    _WV? keyVector;
    if (f.type == 9) {
      f.entries.sort(compare);
      keyVector = vector([for (final e in f.entries) _WV(4, e.key!.at, 1)], 14);
    }
    final v = vector([for (final e in f.entries) e.value], f.type, keyVector);
    frames.removeLast();
    f.entries.clear();
    f.keys.clear();
    return v;
  }

  int commit(_WF f) {
    final v = finish(f);
    var w = 1;
    while (!v.fits(size + ((-size) & (w - 1)), w)) {
      w *= 2;
      if (w > 8) throw const FlexFailure(13);
    }
    align(w);
    value(v, w);
    raw(v.packed(w), 1);
    raw(w, 1);
    final out = calloc<Uint64>();
    bytes = Uint8List(0);
    data = ByteData(0);
    try {
      final code = core.writerCommit(token, size, out);
      token = 0;
      _check(code);
      return out.value;
    } finally {
      calloc.free(out);
    }
  }
}
