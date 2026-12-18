// ignore_for_file: avoid_print
import 'dart:io';
import 'dart:typed_data';
import 'data_contract.dart';
import 'builder_contract.dart';
import 'package:flex_bootstrap/flex.dart';
import 'package:flex_bootstrap/flex_bootstrap.dart';

void expect(bool yes) {
  if (!yes) throw StateError('data assertion');
}

void fails(int code, void Function() f) {
  try {
    f();
  } on FlexFailure catch (e) {
    expect(e.code == code);
    return;
  }
  throw StateError('expected $code');
}

Future<void> main(List<String> args) async {
  await BootstrapBinding(libraryPath: args[0]).command(
    1,
    input: {
      'resources': {
        'data': {'validate_data': true},
      },
    },
  );
  final flex = Flex(libraryPath: args[0]);
  dataSmoke(flex);
  if (args.length > 1) {
    final base = Directory(args[1]).parent.path;
    queryContract(flex, File('$base/queries.json').readAsStringSync());
    wireContract(
      flex,
      File('${args[1]}/cases.json').readAsStringSync(),
      (name) => File('${args[1]}/$name').readAsBytesSync(),
    );
    final output = args.length > 2 ? Directory(args[2]) : null;
    output?.createSync(recursive: true);
    builderContract(
      flex,
      File('$base/builders.json').readAsStringSync(),
      emit: output == null
          ? null
          : (name, bytes) =>
                File('${output.path}/$name.flex').writeAsBytesSync(bytes),
    );
  }
  print('DART_DATA_PASS');
}

void dataSmoke(Flex flex) {
  final payload = Uint8List.fromList(List.generate(8192, (i) => i & 255));
  for (final capacity in [1, 256, 4096, 65536]) {
    final map = flex.buildMap((b) {
      b.putBytes('bytes', payload);
      b.putList('nested', (l) => l.addInt64(42));
    }, initialCapacity: capacity);
    final list = flex.buildList((b) {
      b.addBytes(payload);
      b.addMap((m) => m.putInt64('n', 42));
    }, initialCapacity: capacity);
    expect(
      map.getBytes('bytes').length == payload.length &&
          map.getBytes('bytes').get(8191) == 255,
    );
    expect(map.getList('nested').getInt64(0) == 42);
    expect(
      list.getBytes(0).length == payload.length &&
          list.getMap(1).getInt64('n') == 42,
    );
    expect(flex.readMap(map.toBytes()).getBytes('bytes').get(8191) == 255);
    expect(flex.readList(list.toBytes()).getMap(1).getInt64('n') == 42);
  }
  var invoked = false;
  for (final capacity in [-1, 0, 0x7fffffffffffffff]) {
    final code = capacity <= 0 ? 20 : 13;
    fails(
      code,
      () => flex.buildMap((_) {
        invoked = true;
      }, initialCapacity: capacity),
    );
    fails(
      code,
      () => flex.buildList((_) {
        invoked = true;
      }, initialCapacity: capacity),
    );
  }
  expect(!invoked);

  // Fast typed-array staging must still make an independent immutable result.
  final bytes = Uint8List.fromList([0, 128, 255]);
  final ints = Int64List.fromList([-9223372036854775808, 9223372036854775807]);
  final floats = Float64List.fromList([-0.0, 1.5, 1e100]);
  final copied = flex.buildMap((m) {
    m.putBytes('bytes', bytes);
    m.putInt64List('ints', ints);
    m.putFloat64List('floats', floats);
    m.putList('nested', (l) {
      l.addBytes(bytes);
      l.addInt64List(ints);
      l.addFloat64List(floats);
    });
  });
  bytes[2] = 0;
  ints[0] = 7;
  floats[0] = 7;
  expect(copied.getBytes('bytes').get(2) == 255);
  expect(copied.getInt64List('ints').get(0) == -9223372036854775808);
  expect(copied.getFloat64List('floats').get(0).isNegative);
  expect(copied.getList('nested').getBytes(0).get(2) == 255);
  expect(
    copied.getList('nested').getInt64List(1).get(0) == -9223372036854775808,
  );
  expect(copied.getList('nested').getFloat64List(2).get(0).isNegative);
  for (final invalid in [-1, 256]) {
    fails(20, () => flex.buildMap((m) => m.putBytes('bad', [invalid])));
    fails(20, () => flex.buildList((l) => l.addBytes([invalid])));
  }
  late FlexMapBuilder escaped;
  final map = flex.buildMap((m) {
    escaped = m;
    m.putString('name', 'Alice\u0000你好😀');
    m.putInt64('health', 100);
    m.putNull('null');
    m.putBool('bool', true);
    m.putFloat64('negative', -0.0);
    m.putBytes('blob', [0, 255]);
    m.putInt64List('ints', [-9223372036854775808, 9223372036854775807]);
    m.putFloat64List('floats', [-0.0, 1.5, 1e100]);
    m.putList('tags', (l) {
      l.addString('online');
      l.addMap((m) => m.putBool('active', true));
      l.addList((l) {});
    });
    for (final k in ['', 'a', 'aa', 'A', 'é', 'e\u0301', '设置', '😀']) {
      m.putInt64(k, k.length);
    }
  });
  final absent = flex.buildMap((_) {});
  expect(absent.indexOf('') == -1);
  for (final target in [map, absent]) {
    for (final index in [-1, target.length, 0x7fffffffffffffff]) {
      fails(24, () => target.typeAt(index));
      fails(24, () => target.isNullAt(index));
      fails(24, () => target.getInt64At(index));
      fails(24, () => target.getFloat64At(index));
      fails(24, () => target.getBoolAt(index));
      fails(24, () => target.getMapAt(index));
      fails(24, () => target.getListAt(index));
      fails(24, () => target.getStringAt(index));
      fails(24, () => target.getBytesAt(index));
      fails(24, () => target.getInt64ListAt(index));
      fails(24, () => target.getFloat64ListAt(index));
    }
  }
  for (final key in ['\u0000', '\ud800', '\udc00']) {
    fails(25, () => map.indexOf(key));
  }
  final nullIndex = map.indexOf('null');
  expect(map.isNullAt(nullIndex));
  fails(22, () => map.getInt64At(nullIndex));
  fails(22, () => map.getFloat64At(nullIndex));
  fails(22, () => map.getBoolAt(nullIndex));
  fails(22, () => map.getMapAt(nullIndex));
  fails(22, () => map.getListAt(nullIndex));
  fails(22, () => map.getStringAt(nullIndex));
  fails(22, () => map.getBytesAt(nullIndex));
  fails(22, () => map.getInt64ListAt(nullIndex));
  fails(22, () => map.getFloat64ListAt(nullIndex));
  expect(!map.isNullAt(map.indexOf('health')));
  fails(22, () => map.getFloat64At(map.indexOf('health')));
  fails(22, () => map.getInt64At(map.indexOf('negative')));
  expect(map.indexOf('é') != map.indexOf('e\u0301'));
  expect(map.getString('name').toString() == 'Alice\u0000你好😀');
  expect(map.getInt64('health') == 100);
  expect(map.getInt64(FlexKey('health')) == 100);
  expect(map.isNull('null'));
  expect(map.getBool('bool'));
  expect(map.getFloat64('negative').isNegative);
  expect(map.getBytes('blob').get(1) == 255);
  expect(map.getInt64List('ints').get(0) == -9223372036854775808);
  expect(map.getFloat64List('floats').get(2) == 1e100);
  expect(map.getList('tags').getMap(1).getBool('active'));
  expect(!map.containsKey('absent'));
  expect(map.getInt64Or('absent', 42) == 42);
  fails(22, () => map.getInt64Or('null', 42));
  fails(23, () => map.getString('absent'));
  fails(22, () => map.getFloat64('health'));
  fails(27, () => escaped.putNull('late'));
  for (final k in ['', 'a', 'aa', 'A', 'é', 'e\u0301', '设置', '😀']) {
    expect(map.getInt64(k) == k.length);
    expect(map.getInt64(FlexKey(k)) == k.length);
  }
  for (final k in ['\u0000', 'a\u0000', '\ud800', '\udc00', 'x\ud800!']) {
    fails(25, () => map.containsKey(k));
    fails(25, () => FlexKey(k));
  }
  final keys = map.keys.map((k) => k.toString()).toList();
  expect(keys.toSet().length == map.length);
  fails(
    26,
    () => flex.buildMap((m) {
      m.putNull('x');
      try {
        m.putNull('x');
      } catch (_) {}
    }),
  );
  fails(
    25,
    () => flex.buildMap((m) {
      try {
        m.putString('bad', '\ud800');
      } catch (_) {}
    }),
  );
  fails(
    28,
    () => flex.buildMap((m) {
      m.putMap('c', (c) {
        m.putNull('bad');
      });
    }),
  );
  final child = map.getList('tags').getMap(1);
  expect(flex.readMap(child.toBytes()).getBool('active'));
  final copy = map.toBytes();
  copy[0] ^= 255;
  expect(map.getInt64('health') == 100);
  final restored = flex.readMap(map.toBytes());
  expect(restored.getInt64('health') == 100);
  final empty = flex.buildMap((m) {
    m.putInt64List('i', []);
    m.putFloat64List('f', []);
    m.putMap('m', (m) {});
  });
  expect(empty.getInt64List('i').isEmpty);
  expect(empty.getFloat64List('f').isEmpty);
  expect(empty.getMap('m').isEmpty);
  fails(24, () => empty.keyAt(-1));
  fails(24, () => map.getInt64List('ints').get(2));
  fails(
    28,
    () => flex.buildMap((m) async {
      m.putNull('sync');
    }),
  );
  // Independent roots can be collected while deeply nested views remain usable.
  FlexString orphan() {
    return flex
        .buildMap((m) => m.putMap('c', (m) => m.putString('x', 'alive')))
        .getMapAt(0)
        .getStringAt(0);
  }

  final kept = orphan();
  for (var i = 0; i < 300; i++) {
    flex.buildMap((m) => m.putBytes('padding', Uint8List(16384)));
  }
  expect(kept.toString() == 'alive');
}
