part of '../flex.dart';

// Metadata is cached per view. Scalar reads stay in primitive slots.
final class _Node implements Finalizable {
  final _Owner owner;
  final int at, width, length, kind, keys, keyWidth;

  const _Node(
    this.owner,
    this.at,
    this.width,
    this.length,
    this.kind, [
    this.keys = 0,
    this.keyWidth = 0,
  ]);
}

_Node _root(_Owner owner) {
  final b = owner.bytes;
  return _decode(owner, b.length - 2 - b.last, b.last, b[b.length - 2]);
}

int _u(_Owner o, int at, int w) => switch (w) {
  1 => o.bytes[at],
  2 => o.data.getUint16(at, Endian.little),
  4 => o.data.getUint32(at, Endian.little),
  8 => o.data.getUint64(at, Endian.little),
  _ => throw const FlexFailure(20),
};

int _i(_Owner o, int at, int w) => switch (w) {
  1 => o.data.getInt8(at),
  2 => o.data.getInt16(at, Endian.little),
  4 => o.data.getInt32(at, Endian.little),
  8 => o.data.getInt64(at, Endian.little),
  _ => throw const FlexFailure(20),
};

double _f(_Owner o, int at, int w) => w == 4
    ? o.data.getFloat32(at, Endian.little)
    : o.data.getFloat64(at, Endian.little);

int _kind(int t) => switch (t) {
  0 => 0,
  26 => 1,
  1 || 6 => 2,
  3 || 8 => 3,
  5 => 4,
  25 => 5,
  9 => 6,
  10 => 7,
  11 || 16 || 19 || 22 => 8,
  13 || 18 || 21 || 24 => 9,
  _ => throw const FlexFailure(21),
};

_Node _decode(_Owner o, int slot, int parent, int packed) {
  final t = packed >> 2, w = 1 << (packed & 3), k = _kind(t);
  if (t == 0 || t == 1 || t == 3 || t == 26)
    return _Node(o, slot, parent, 0, k);
  final at = slot - _u(o, slot, parent);
  if (t == 6 || t == 8) return _Node(o, at, w, 0, k);
  final fixed = switch (t) {
    16 || 18 => 2,
    19 || 21 => 3,
    22 || 24 => 4,
    _ => 0,
  };
  final len = fixed == 0 ? _u(o, at - w, w) : fixed;
  if (t == 9) {
    final s = at - 3 * w;
    return _Node(o, at, w, len, k, s - _u(o, s, w), _u(o, s + w, w));
  }
  return _Node(o, at, w, len, k);
}

int _index(_Node n, int i) {
  if (i < 0 || i >= n.length) throw const FlexFailure(24);
  return i;
}

int _packed(_Node n, int i) => n.kind == 8
    ? 4
    : n.kind == 9
    ? 12
    : n.owner.bytes[n.at + n.length * n.width + i];

_Node _child(_Node n, int i) {
  _index(n, i);
  return _decode(n.owner, n.at + i * n.width, n.width, _packed(n, i));
}

int _intAt(_Node n, int i) {
  _index(n, i);
  final p = _packed(n, i), t = p >> 2, slot = n.at + i * n.width;
  if (t == 1) return _i(n.owner, slot, n.width);
  if (t == 6)
    return _i(n.owner, slot - _u(n.owner, slot, n.width), 1 << (p & 3));
  throw const FlexFailure(22);
}

double _floatAt(_Node n, int i) {
  _index(n, i);
  final p = _packed(n, i), t = p >> 2, slot = n.at + i * n.width;
  if (t == 3) return _f(n.owner, slot, n.width);
  if (t == 8)
    return _f(n.owner, slot - _u(n.owner, slot, n.width), 1 << (p & 3));
  throw const FlexFailure(22);
}

bool _boolAt(_Node n, int i) {
  _index(n, i);
  if (_packed(n, i) >> 2 != 26) throw const FlexFailure(22);
  return _u(n.owner, n.at + i * n.width, n.width) == 1;
}

_Node _typed(_Node n, int i, int kind) {
  final c = _child(n, i);
  if (c.kind != kind) throw const FlexFailure(22);
  return c;
}

// Stream a String's validated UTF-16 as UTF-8 during comparison; no encoded key
// array, substring, iterator, closure or key-wrapper is created by this path.
int _compareString(Uint8List bytes, int at, String key, int budget) {
  final start = at;
  var i = 0;
  while (i < key.length) {
    var cp = key.codeUnitAt(i++);
    if (cp < 128) {
      if (at - start >= budget) throw const FlexFailure(13);
      final stored = bytes[at++];
      if (stored != cp) return ((at - start) << 2) | (stored < cp ? 2 : 1);
      continue;
    }
    if (cp >= 0xd800 && cp <= 0xdbff)
      cp = 0x10000 + ((cp - 0xd800) << 10) + (key.codeUnitAt(i++) - 0xdc00);
    final count = cp < 128
        ? 1
        : cp < 2048
        ? 2
        : cp < 65536
        ? 3
        : 4;
    for (var j = 0; j < count; j++) {
      if (at - start >= budget) throw const FlexFailure(13);
      final query = j == 0
          ? (count == 1
                ? cp
                : count == 2
                ? 0xc0 | (cp >> 6)
                : count == 3
                ? 0xe0 | (cp >> 12)
                : 0xf0 | (cp >> 18))
          : 0x80 | ((cp >> (6 * (count - j - 1))) & 63);
      final stored = bytes[at++];
      if (stored != query)
        return ((at - start) << 2) | (stored < query ? 2 : 1);
    }
  }
  if (at - start >= budget) throw const FlexFailure(13);
  return ((at - start + 1) << 2) | (bytes[at] == 0 ? 0 : 1);
}

int _compareBytes(Uint8List bytes, int at, Uint8List key, int budget) {
  for (var i = 0; i < key.length; i++) {
    if (i >= budget) throw const FlexFailure(13);
    final b = bytes[at++];
    if (b != key[i]) return ((i + 1) << 2) | (b < key[i] ? 2 : 1);
  }
  if (key.length >= budget) throw const FlexFailure(13);
  return ((key.length + 1) << 2) | (bytes[at] == 0 ? 0 : 1);
}

int _locate(_Node n, Object key) {
  if (key is String) {
    _validate(key, key: true, maxBytes: n.owner.limits[0]);
  } else if (key is! FlexKey) {
    throw const FlexFailure(25);
  }
  var lo = 0, hi = n.length, budget = n.owner.limits[3];
  while (lo < hi) {
    final mid = (lo + hi) >> 1,
        slot = n.keys + mid * n.keyWidth,
        at = slot - _u(n.owner, slot, n.keyWidth);
    final cmp = key is String
        ? _compareString(n.owner.bytes, at, key, budget)
        : _compareBytes(n.owner.bytes, at, (key as FlexKey)._bytes, budget);
    budget -= cmp >> 2;
    if ((cmp & 3) == 0) return mid;
    if ((cmp & 3) == 2) {
      lo = mid + 1;
    } else {
      hi = mid;
    }
  }
  return -1;
}

int _find(_Node n, Object key) {
  final at = _locate(n, key);
  if (at < 0) throw const FlexFailure(23);
  return at;
}

sealed class _View implements Finalizable {
  final _Node _n;

  const _View(this._n);

  int get length => _n.length;

  bool get isEmpty => length == 0;
}

final class FlexString extends _View {
  const FlexString._(super.n);

  /// Explicit conversion allocates the language String; lookups never call it.
  @override
  String toString() =>
      const Utf8Decoder().convert(_n.owner.bytes, _n.at, _n.at + length);

  Uint8List toBytes() => Uint8List.fromList(
    Uint8List.sublistView(_n.owner.bytes, _n.at, _n.at + length),
  );
}

final class FlexBytes extends _View {
  const FlexBytes._(super.n);

  int get(int index) => _n.owner.bytes[_n.at + _index(_n, index)];

  Uint8List toBytes() => Uint8List.fromList(
    Uint8List.sublistView(_n.owner.bytes, _n.at, _n.at + length),
  );
}

final class FlexInt64List extends _View {
  const FlexInt64List._(super.n);

  int get(int index) => _intAt(_n, index);

  Int64List toList() => Int64List.fromList(List.generate(length, get));
}

final class FlexFloat64List extends _View {
  const FlexFloat64List._(super.n);

  double get(int index) => _floatAt(_n, index);

  Float64List toList() => Float64List.fromList(List.generate(length, get));
}

final class FlexMap extends _View {
  const FlexMap._(super.n);

  FlexType typeOf(Object key) =>
      FlexType.values[_kind(_packed(_n, _find(_n, key)) >> 2)];

  bool isNull(Object key) => typeOf(key) == FlexType.nullValue;

  int getInt64(Object key) => _intAt(_n, _find(_n, key));

  double getFloat64(Object key) => _floatAt(_n, _find(_n, key));

  bool getBool(Object key) => _boolAt(_n, _find(_n, key));

  FlexMap getMap(Object key) => FlexMap._(_typed(_n, _find(_n, key), 6));

  FlexList getList(Object key) => FlexList._(_typed(_n, _find(_n, key), 7));

  FlexString getString(Object key) =>
      FlexString._(_typed(_n, _find(_n, key), 4));

  FlexBytes getBytes(Object key) => FlexBytes._(_typed(_n, _find(_n, key), 5));

  FlexInt64List getInt64List(Object key) =>
      FlexInt64List._(_typed(_n, _find(_n, key), 8));

  FlexFloat64List getFloat64List(Object key) =>
      FlexFloat64List._(_typed(_n, _find(_n, key), 9));

  bool containsKey(Object key) => _locate(_n, key) >= 0;

  int getInt64Or(Object key, int fallback) {
    final at = _locate(_n, key);
    return at < 0 ? fallback : _intAt(_n, at);
  }

  /// Position in this Map's UTF-8 key order; -1 if absent.
  int indexOf(Object key) => _locate(_n, key);

  FlexType typeAt(int index) =>
      FlexType.values[_kind(_packed(_n, _index(_n, index)) >> 2)];

  bool isNullAt(int index) => typeAt(index) == FlexType.nullValue;

  int getInt64At(int index) => _intAt(_n, _index(_n, index));

  double getFloat64At(int index) => _floatAt(_n, _index(_n, index));

  bool getBoolAt(int index) => _boolAt(_n, _index(_n, index));

  FlexMap getMapAt(int index) => FlexMap._(_typed(_n, _index(_n, index), 6));

  FlexList getListAt(int index) => FlexList._(_typed(_n, _index(_n, index), 7));

  FlexString getStringAt(int index) =>
      FlexString._(_typed(_n, _index(_n, index), 4));

  FlexBytes getBytesAt(int index) =>
      FlexBytes._(_typed(_n, _index(_n, index), 5));

  FlexInt64List getInt64ListAt(int index) =>
      FlexInt64List._(_typed(_n, _index(_n, index), 8));

  FlexFloat64List getFloat64ListAt(int index) =>
      FlexFloat64List._(_typed(_n, _index(_n, index), 9));

  FlexString keyAt(int index) {
    _index(_n, index);
    final slot = _n.keys + index * _n.keyWidth,
        at = slot - _u(_n.owner, slot, _n.keyWidth);
    var end = at;
    while (_n.owner.bytes[end] != 0) {
      end++;
    }
    return FlexString._(_Node(_n.owner, at, 1, end - at, 4));
  }

  Iterable<FlexString> get keys sync* {
    for (var i = 0; i < length; i++) {
      yield keyAt(i);
    }
  }

  /// Returns an independent encoding, including when this is a child view.
  Uint8List toBytes() {
    final root = _root(_n.owner);
    if (root.at == _n.at && root.kind == _n.kind)
      return Uint8List.fromList(_n.owner.bytes);
    final rebuilt = _n.owner.core.build(_n.kind, (b) => _copy(_n, b));
    return Uint8List.fromList(rebuilt.owner.bytes);
  }
}

final class FlexList extends _View {
  const FlexList._(super.n);

  FlexType typeOf(int key) =>
      FlexType.values[_kind(_packed(_n, _index(_n, key)) >> 2)];

  bool isNull(int key) => typeOf(key) == FlexType.nullValue;

  int getInt64(int key) => _intAt(_n, _index(_n, key));

  double getFloat64(int key) => _floatAt(_n, _index(_n, key));

  bool getBool(int key) => _boolAt(_n, _index(_n, key));

  FlexMap getMap(int key) => FlexMap._(_typed(_n, _index(_n, key), 6));

  FlexList getList(int key) => FlexList._(_typed(_n, _index(_n, key), 7));

  FlexString getString(int key) => FlexString._(_typed(_n, _index(_n, key), 4));

  FlexBytes getBytes(int key) => FlexBytes._(_typed(_n, _index(_n, key), 5));

  FlexInt64List getInt64List(int key) =>
      FlexInt64List._(_typed(_n, _index(_n, key), 8));

  FlexFloat64List getFloat64List(int key) =>
      FlexFloat64List._(_typed(_n, _index(_n, key), 9));

  /// Returns an independent encoding, including when this is a child view.
  Uint8List toBytes() {
    final root = _root(_n.owner);
    if (root.at == _n.at && root.kind == _n.kind)
      return Uint8List.fromList(_n.owner.bytes);
    final rebuilt = _n.owner.core.build(_n.kind, (b) => _copy(_n, b));
    return Uint8List.fromList(rebuilt.owner.bytes);
  }
}

void _copy(_Node n, _Builder builder) {
  for (var i = 0; i < n.length; i++) {
    String? key;
    if (n.kind == 6) key = FlexMap._(n).keyAt(i).toString();
    final c = _child(n, i);
    switch (c.kind) {
      case 0:
        builder.scalar(key, 0, null);
      case 1:
        builder.scalar(key, 1, _boolAt(n, i));
      case 2:
        builder.scalar(key, 2, _intAt(n, i));
      case 3:
        builder.scalar(key, 3, _floatAt(n, i));
      case 4:
        builder.blob(key, FlexString._(c).toString(), true);
      case 5:
        builder.blob(key, FlexBytes._(c).toBytes(), false);
      case 6:
      case 7:
        builder.nested(key, c.kind, (b) => _copy(c, b));
      case 8:
        builder.numbers(key, FlexInt64List._(c).toList(), false);
      case 9:
        builder.numbers(key, FlexFloat64List._(c).toList(), true);
    }
  }
}
