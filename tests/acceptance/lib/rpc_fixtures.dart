import 'dart:typed_data';
import 'package:flex_bootstrap/flex.dart';

// Ordinary language values are prepared outside every timed operation.
Map<String, Map<String, Object?>> rpcPayloads() => {
  'minimal': {'n': 42},
  'small': {'n': 42, 'text': 'hello 中文😀'},
  'scalars16': {
    'n': 42,
    for (var i = 0; i < 15; i++) 'v$i': i.isEven ? i : i + .5,
  },
  'mixed': {
    'n': 42,
    'null': null,
    'enabled': true,
    'ratio': 1.25,
    'text': 'hello',
    'bytes': Uint8List.fromList([0, 128, 255]),
    'ints': Int64List.fromList([-9223372036854775808, 9223372036854775807]),
    'floats': Float64List.fromList([-0.0, 1.5, 1e100]),
  },
  'unicode-keys': {'n': 42, '设置': '开启😀', 'é': 'e\u0301', '😀': 7, '': false},
  'nested-small': {
    'n': 42,
    'user': {
      'id': 7,
      'name': 'Alice',
      'flags': [true, null, '在线'],
    },
    'emptyMap': <String, Object?>{},
    'emptyList': <Object?>[],
  },
  'nested-depth16': {
    'n': 42,
    'child': List.generate(16, (i) => i).fold<Object?>(
      'leaf',
      (child, i) => <String, Object?>{'level': i, 'child': child},
    ),
  },
  for (final count in [64, 512, 4096])
    'map$count': {'n': 42, for (var i = 0; i < count; i++) 'field_$i': i},
  'records256': {
    'n': 42,
    'records': List.generate(
      256,
      (i) => <String, Object?>{
        'id': i,
        'name': 'user_$i',
        'active': i.isEven,
        'location': <Object?>[i + .25, -i - .5],
      },
    ),
  },
  for (final count in [8, 2048, 16384])
    'typed$count': {
      'n': 42,
      'numbers': Int64List.fromList(List.generate(count, (i) => i)),
    },
  'float2048': {
    'n': 42,
    'numbers': Float64List.fromList(List.generate(2048, (i) => i + .25)),
  },
  'list2048': {'n': 42, 'numbers': List<Object?>.generate(2048, (i) => i)},
  for (final size in [64, 4096, 65536, 262144, 1048576])
    'blob${size ~/ 1024 == 0 ? '${size}b' : '${size ~/ 1024}k'}': {
      'n': 42,
      'bytes': Uint8List(size)..fillRange(0, size, 93),
    },
  'ascii64k': {'n': 42, 'text': 'abcdefgh' * 8192},
  // Same UTF-8 byte size as ascii64k; includes non-BMP characters.
  'unicode64k': {'n': 42, 'text': '中文😀abcdef' * 4096},
};

FlexMap buildPayload(Flex flex, Map<String, Object?> input) =>
    flex.buildMap((b) => fillMap(b, input));

void fillMap(FlexMapBuilder b, Map<String, Object?> input) {
  for (final e in input.entries) {
    switch (e.value) {
      case null:
        b.putNull(e.key);
      case bool v:
        b.putBool(e.key, v);
      case int v:
        b.putInt64(e.key, v);
      case double v:
        b.putFloat64(e.key, v);
      case String v:
        b.putString(e.key, v);
      case Uint8List v:
        b.putBytes(e.key, v);
      case Int64List v:
        b.putInt64List(e.key, v);
      case Float64List v:
        b.putFloat64List(e.key, v);
      case Map<String, Object?> v:
        b.putMap(e.key, (m) => fillMap(m, v));
      case List<Object?> v:
        b.putList(e.key, (l) => fillList(l, v));
      default:
        throw StateError('Unsupported fixture ${e.value.runtimeType}');
    }
  }
}

void fillList(FlexListBuilder b, List<Object?> input) {
  for (final value in input) {
    switch (value) {
      case null:
        b.addNull();
      case bool v:
        b.addBool(v);
      case int v:
        b.addInt64(v);
      case double v:
        b.addFloat64(v);
      case String v:
        b.addString(v);
      case Uint8List v:
        b.addBytes(v);
      case Int64List v:
        b.addInt64List(v);
      case Float64List v:
        b.addFloat64List(v);
      case Map<String, Object?> v:
        b.addMap((m) => fillMap(m, v));
      case List<Object?> v:
        b.addList((l) => fillList(l, v));
      default:
        throw StateError('Unsupported fixture');
    }
  }
}

// Deliberately exercise full conversion to ordinary Dart objects. This includes
// key conversion and indexed traversal without repeated binary searches.
Object? materialize(Object view) {
  if (view is FlexMap) {
    final result = <String, Object?>{};
    for (var i = 0; i < view.length; i++) {
      result[view.keyAt(i).toString()] = readMapAt(view, i);
    }
    return result;
  }
  final list = view as FlexList;
  return [
    for (var i = 0; i < list.length; i++) readValue(list, i, list.typeOf(i)),
  ];
}

Object? readMapAt(FlexMap view, int index) => switch (view.typeAt(index)) {
  FlexType.nullValue => null,
  FlexType.boolValue => view.getBoolAt(index),
  FlexType.int64 => view.getInt64At(index),
  FlexType.float64 => view.getFloat64At(index),
  FlexType.string => view.getStringAt(index).toString(),
  FlexType.bytes => view.getBytesAt(index).toBytes(),
  FlexType.int64List => view.getInt64ListAt(index).toList(),
  FlexType.float64List => view.getFloat64ListAt(index).toList(),
  FlexType.map => materialize(view.getMapAt(index)),
  FlexType.list => materialize(view.getListAt(index)),
};

Object? readValue(dynamic view, Object key, FlexType type) => switch (type) {
  FlexType.nullValue => null,
  FlexType.boolValue => view.getBool(key) as bool,
  FlexType.int64 => view.getInt64(key) as int,
  FlexType.float64 => view.getFloat64(key) as double,
  FlexType.string => (view.getString(key) as FlexString).toString(),
  FlexType.bytes => (view.getBytes(key) as FlexBytes).toBytes(),
  FlexType.int64List => (view.getInt64List(key) as FlexInt64List).toList(),
  FlexType.float64List =>
    (view.getFloat64List(key) as FlexFloat64List).toList(),
  FlexType.map => materialize(view.getMap(key) as FlexMap),
  FlexType.list => materialize(view.getList(key) as FlexList),
};

// Order independent for Map (FlexBuffers sorts keys), order sensitive for List.
int payloadChecksum(Object? value) {
  const mask = 0x3fffffff;
  switch (value) {
    case null:
      return 17;
    case bool v:
      return v ? 19 : 23;
    case int v:
      return (v ^ (v >> 32)) & mask;
    case double v:
      return v.hashCode & mask;
    case String v:
      var h = 29;
      for (var i = 0; i < v.length; i++) {
        h = (h * 31 + v.codeUnitAt(i)) & mask;
      }
      return h;
    case Map v:
      var h = v.length;
      for (final e in v.entries) {
        h = (h + (payloadChecksum(e.key) ^ payloadChecksum(e.value))) & mask;
      }
      return h;
    case List v:
      var h = v.length;
      for (final x in v) {
        h = (h * 31 + payloadChecksum(x)) & mask;
      }
      return h;
    default:
      throw StateError('Unsupported checksum value');
  }
}
