// Shared by standalone JIT/AOT tests and Flutter acceptance hosts.
import 'dart:convert';
import 'dart:typed_data';
import 'package:flex_bootstrap/flex.dart';
import 'data_contract.dart' show ensure, expectFailure, checkCollection;

void builderContract(
  Flex flex,
  String json, {
  void Function(String, Uint8List)? emit,
}) {
  final cases = jsonDecode(json) as Map;
  ensure(cases['version'] == 1);
  void checkRootList(FlexList l) {
    ensure(l.length == 8 && l.getString(0).toString() == 'head');
    ensure(l.getList(1).isEmpty && l.getMap(2).isEmpty);
    ensure(
      l.getInt64List(3).get(0) == -128 && l.getInt64List(3).get(1) == 32768,
    );
    ensure(l.getFloat64List(4).isEmpty);
    ensure(l.getBytes(5).get(0) == 0 && l.getBytes(5).get(1) == 255);
    ensure(l.getMap(6).getString('name').toString() == 'tail');
    ensure(l.getString(7).toString() == '尾');
  }

  final rootList = flex.buildList((l) {
    l.addString('head');
    l.addList((_) {});
    l.addMap((_) {});
    l.addInt64List([-128, 32768]);
    l.addFloat64List([]);
    l.addBytes([0, 255]);
    l.addMap((m) => m.putString('name', 'tail'));
    l.addString('尾');
  });
  checkRootList(rootList);
  final listWire = rootList.toBytes();
  checkRootList(flex.readList(listWire));
  emit?.call('root-list', listWire);
  void verify(String name, FlexMap map, void Function(FlexMap) check) {
    check(map);
    final wire = map.toBytes();
    check(flex.readMap(wire)); // Independent Rust input validation as well.
    emit?.call(name, wire);
  }

  final keys = (cases['keys'] as List).cast<String>();
  final encoded = keys.map(utf8.encode).toList();
  final sorted = List<int>.generate(keys.length, (i) => i)
    ..sort((a, b) {
      final x = encoded[a], y = encoded[b];
      for (var i = 0; i < x.length && i < y.length; i++) {
        if (x[i] != y[i]) return x[i] - y[i];
      }
      return x.length - y.length;
    });
  final orders = [
    sorted,
    sorted.reversed.toList(),
    [
      for (var parity = 0; parity < 2; parity++)
        for (var i = parity; i < keys.length; i += 2) i,
    ],
  ];
  for (var order = 0; order < orders.length; order++) {
    final map = flex.buildMap((m) {
      for (final i in orders[order]) {
        m.putInt64(keys[i], i);
      }
    });
    verify('keys-$order', map, (m) {
      ensure(m.length == keys.length);
      for (var i = 0; i < keys.length; i++) {
        ensure(m.getInt64(keys[i]) == i, 'key $i');
        ensure(m.getInt64(FlexKey(keys[i])) == i);
        ensure(m.keyAt(i).toString() == keys[sorted[i]], 'key order $i');
      }
    });
  }

  for (final n in (cases['payload_lengths'] as List).cast<int>()) {
    final bytes = Uint8List.fromList([
      for (var i = 0; i < n; i++) (i * 37 + 11) & 255,
    ]);
    final text = '${List.filled(n ~/ 6, 'é😀').join()}${'x' * (n % 6)}';
    final map = flex.buildMap((m) {
      m.putMap('head', (c) => c.putString('name', '先\u0000é😀'));
      m.putBytes('payload', bytes);
      m.putString('text', text);
      m.putMap('tail', (c) {
        c.putBool('name', true); // A shared key must not share its value/type.
        c.putString('', '尾');
      });
    });
    verify('growth-$n', map, (m) {
      ensure(m.length == 4);
      ensure(m.getMap('head').getString('name').toString() == '先\u0000é😀');
      final b = m.getBytes('payload');
      ensure(b.length == n && m.getString('text').length == n);
      for (var i = 0; i < n; i++) {
        ensure(b.get(i) == bytes[i], 'growth-$n byte $i');
      }
      ensure(m.getString('text').toString() == text);
      ensure(m.getMap('tail').getBool('name'));
      ensure(m.getMap('tail').getString('').toString() == '尾');
    });
  }

  for (final n in (cases['list_lengths'] as List).cast<int>()) {
    final ints = Int64List.fromList([for (var i = 0; i < n; i++) i - 128]);
    final floats = Float64List.fromList([for (var i = 0; i < n; i++) i + 0.5]);
    final map = flex.buildMap((m) {
      m.putList('list', (l) {
        for (var i = 0; i < n; i++) {
          l.addInt64(ints[i]);
        }
      });
      m.putInt64List('ints', ints);
      m.putFloat64List('floats', floats);
    });
    verify('list-$n', map, (m) {
      final l = m.getList('list'), a = m.getInt64List('ints');
      final b = m.getFloat64List('floats');
      ensure(l.length == n && a.length == n && b.length == n);
      for (var i = 0; i < n; i++) {
        ensure(l.getInt64(i) == ints[i] && a.get(i) == ints[i]);
        ensure(b.get(i) == floats[i]);
      }
    });
  }

  final integers = [
    for (final s in cases['integers'] as List) int.parse(s as String),
  ];
  final floatBits = cases['float_bits'] as List;
  final doubles = <double>[];
  for (final s in floatBits) {
    final hex = s as String;
    final bits = ByteData(8)
      ..setUint32(0, int.parse(hex.substring(0, 8), radix: 16), Endian.big)
      ..setUint32(4, int.parse(hex.substring(8), radix: 16), Endian.big);
    doubles.add(bits.getFloat64(0, Endian.big));
  }
  final numeric = flex.buildMap((m) {
    for (var i = 0; i < integers.length; i++) {
      m.putMap('i$i', (c) => c.putInt64('v', integers[i]));
    }
    for (var i = 0; i < doubles.length; i++) {
      m.putMap('f$i', (c) => c.putFloat64('v', doubles[i]));
    }
    m.putInt64List('ints', integers);
    m.putFloat64List('floats', doubles);
  });
  verify('numeric', numeric, (m) {
    for (var i = 0; i < integers.length; i++) {
      ensure(m.getMap('i$i').getInt64('v') == integers[i]);
      ensure(m.getInt64List('ints').get(i) == integers[i]);
    }
    for (var i = 0; i < doubles.length; i++) {
      void same(double actual) {
        final expected = doubles[i];
        ensure(
          expected.isNaN
              ? actual.isNaN
              : actual == expected && actual.isNegative == expected.isNegative,
          'float ${floatBits[i]}',
        );
      }

      same(m.getMap('f$i').getFloat64('v'));
      same(m.getFloat64List('floats').get(i));
    }
  });

  final count = cases['record_count'] as int;
  final records = flex.buildMap(
    (m) => m.putList('records', (l) {
      for (var i = 0; i < count; i++) {
        l.addMap((c) {
          c.putInt64('id', i);
          c.putString('name', '设置😀');
          c.putInt64('é', i);
          c.putInt64('e\u0301', -i - 1);
        });
      }
    }),
  );
  verify('records', records, (m) {
    final l = m.getList('records');
    ensure(l.length == count);
    for (var i = 0; i < count; i++) {
      final c = l.getMap(i);
      ensure(c.length == 4 && c.getInt64('id') == i);
      ensure(c.getString('name').toString() == '设置😀');
      ensure(c.getInt64('é') == i && c.getInt64('e\u0301') == -i - 1);
    }
  });

  // Snapshot at the setter, not only at build completion or batch submission.
  for (final typed in [false, true]) {
    final bytes = typed ? Uint8List.fromList([0, 255]) : <int>[0, 255];
    final ints = typed ? Int64List.fromList([-128, 32768]) : <int>[-128, 32768];
    final floats = typed
        ? Float64List.fromList([-0.0, 1.5])
        : <double>[-0.0, 1.5];
    final map = flex.buildMap((m) {
      m.putBytes('bytes', bytes);
      m.putInt64List('ints', ints);
      m.putFloat64List('floats', floats);
      bytes[1] = 7;
      ints[0] = 7;
      floats[0] = 7;
      m.putList('nested', (l) {
        l.addBytes(bytes);
        l.addInt64List(ints);
        l.addFloat64List(floats);
        bytes[1] = 9;
        ints[0] = 9;
        floats[0] = 9;
      });
    });
    verify('snapshot-${typed ? 1 : 0}', map, (m) {
      ensure(m.getBytes('bytes').get(1) == 255);
      ensure(m.getInt64List('ints').get(0) == -128);
      ensure(m.getFloat64List('floats').get(0).isNegative);
      final l = m.getList('nested');
      ensure(l.getBytes(0).get(1) == 7 && l.getInt64List(1).get(0) == 7);
      ensure(l.getFloat64List(2).get(0) == 7);
    });
  }

  for (var i = 0; i < (cases['random_models'] as List).length; i++) {
    final model = (cases['random_models'] as List)[i] as List;
    final Object result = model[0] == 'm'
        ? flex.buildMap((m) => _emitModel(m, model))
        : flex.buildList((l) => _emitModel(l, model));
    checkCollection(result, model);
    final wire = result is FlexMap
        ? result.toBytes()
        : (result as FlexList).toBytes();
    checkCollection(
      model[0] == 'm' ? flex.readMap(wire) : flex.readList(wire),
      model,
    );
    emit?.call('random-$i', wire);
  }

  final wideInts = Int64List.view(
    Int64List.fromList([
      7,
      -9223372036854775808,
      9223372036854775807,
      7,
    ]).buffer,
    8,
    2,
  );
  final wideFloats = Float64List.view(
    Float64List.fromList([7, 1e100, -1e100, 7]).buffer,
    8,
    2,
  );
  final wide = flex.buildMap((m) {
    m.putInt64List('ints', wideInts);
    m.putFloat64List('floats', wideFloats);
    wideInts.fillRange(0, 2, 0);
    wideFloats.fillRange(0, 2, 0);
  });
  verify('snapshot-wide', wide, (m) {
    ensure(
      m.getInt64List('ints').get(0) == -9223372036854775808 &&
          m.getInt64List('ints').get(1) == 9223372036854775807,
    );
    ensure(
      m.getFloat64List('floats').get(0) == 1e100 &&
          m.getFloat64List('floats').get(1) == -1e100,
    );
  });
  var caught = false;
  expectFailure(
    26,
    () => flex.buildMap((m) {
      m.putInt64('same', 1);
      m.putMap('child', (c) => c.putInt64('same', 2));
      expectFailure(26, () => m.putNull('same'));
      caught = true;
      expectFailure(26, () => m.putNull('after'));
    }),
  );
  ensure(caught, 'duplicate must fail at setter');
  final sentinel = StateError('nested callback');
  try {
    flex.buildMap((m) {
      try {
        m.putList('bad', (l) => throw sentinel);
      } catch (e) {
        ensure(identical(e, sentinel));
      }
    });
    throw StateError('swallowed nested failure');
  } catch (e) {
    ensure(identical(e, sentinel));
  }

  late FlexMapBuilder childBuilder;
  final stable = flex
      .buildMap((m) {
        // A separately failed build must not poison this build's session.
        expectFailure(
          26,
          () => flex.buildMap((c) {
            c.putNull('x');
            c.putNull('x');
          }),
        );
        m.putMap('child', (c) {
          childBuilder = c;
          c.putString('value', 'stable');
        });
      })
      .getMap('child');
  expectFailure(27, () => childBuilder.putNull('late'));
  for (var i = 0; i < 20; i++) {
    flex.buildMap((m) => m.putBytes('scratch', Uint8List(4096 + i)));
  }
  ensure(stable.getString('value').toString() == 'stable');
}

void _emitModel(Object b, List model) {
  for (final entry in model[1] as List) {
    final key = b is FlexMapBuilder ? (entry as List)[0] as String : '';
    final v = (b is FlexMapBuilder ? (entry as List)[1] : entry) as List;
    switch (v[0]) {
      case 'n':
        if (b is FlexMapBuilder) {
          b.putNull(key);
        } else {
          (b as FlexListBuilder).addNull();
        }
      case 'b':
        if (b is FlexMapBuilder) {
          b.putBool(key, v[1] as bool);
        } else {
          (b as FlexListBuilder).addBool(v[1] as bool);
        }
      case 'i':
        if (b is FlexMapBuilder) {
          b.putInt64(key, v[1] as int);
        } else {
          (b as FlexListBuilder).addInt64(v[1] as int);
        }
      case 'f':
        if (b is FlexMapBuilder) {
          b.putFloat64(key, (v[1] as num).toDouble());
        } else {
          (b as FlexListBuilder).addFloat64((v[1] as num).toDouble());
        }
      case 's':
        if (b is FlexMapBuilder) {
          b.putString(key, v[1] as String);
        } else {
          (b as FlexListBuilder).addString(v[1] as String);
        }
      case 'x':
        if (b is FlexMapBuilder) {
          b.putBytes(key, (v[1] as List).cast<int>());
        } else {
          (b as FlexListBuilder).addBytes((v[1] as List).cast<int>());
        }
      case 'il':
        if (b is FlexMapBuilder) {
          b.putInt64List(key, (v[1] as List).cast<int>());
        } else {
          (b as FlexListBuilder).addInt64List((v[1] as List).cast<int>());
        }
      case 'fl':
        if (b is FlexMapBuilder) {
          b.putFloat64List(key, [
            for (final x in v[1] as List) (x as num).toDouble(),
          ]);
        } else {
          (b as FlexListBuilder).addFloat64List([
            for (final x in v[1] as List) (x as num).toDouble(),
          ]);
        }
      case 'm':
        if (b is FlexMapBuilder) {
          b.putMap(key, (c) => _emitModel(c, v));
        } else {
          (b as FlexListBuilder).addMap((c) => _emitModel(c, v));
        }
      case 'l':
        if (b is FlexMapBuilder) {
          b.putList(key, (c) => _emitModel(c, v));
        } else {
          (b as FlexListBuilder).addList((c) => _emitModel(c, v));
        }
    }
  }
}
