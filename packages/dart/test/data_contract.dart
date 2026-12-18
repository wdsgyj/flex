// Shared test helper; never part of the public library.
import 'dart:convert';
import 'dart:typed_data';
import 'package:flex_bootstrap/flex.dart';

void ensure(bool yes, [Object? detail]) {
  if (!yes) throw StateError('Contract mismatch: $detail');
}

void expectFailure(int code, void Function() body) {
  try {
    body();
  } on FlexFailure catch (e) {
    ensure(e.code == code, 'error ${e.code}, wanted $code');
    return;
  }
  throw StateError('expected $code');
}

void queryContract(Flex flex, String json) {
  final cases = jsonDecode(json) as Map;
  final keys = (cases['keys'] as List).cast<String>();
  final map = flex.buildMap((m) {
    for (var i = 0; i < keys.length; i++) {
      m.putInt64(keys[i], i);
    }
  });
  for (final q in cases['queries'] as List) {
    final k = q['key'] as String;
    if (q['error'] != null) {
      expectFailure(q['error'] as int, () => map.getInt64(k));
      expectFailure(q['error'] as int, () => map.getInt64(FlexKey(k)));
      ensure(!map.containsKey(k));
      ensure(map.indexOf(k) == -1 && map.indexOf(FlexKey(k)) == -1);
    } else {
      ensure(map.getInt64(k) == q['value'], k);
      ensure(map.getInt64(FlexKey(k)) == q['value'], k);
    }
  }
  for (final codes in cases['invalid_utf16'] as List) {
    final k = String.fromCharCodes((codes as List).cast<int>());
    expectFailure(25, () => map.containsKey(k));
    expectFailure(25, () => map.indexOf(k));
    expectFailure(25, () => FlexKey(k));
  }
  final sorted = keys.toList()
    ..sort((a, b) {
      final x = utf8.encode(a), y = utf8.encode(b);
      for (var i = 0; i < x.length && i < y.length; i++) {
        if (x[i] != y[i]) return x[i] - y[i];
      }
      return x.length - y.length;
    });
  for (var i = 0; i < sorted.length; i++) {
    ensure(map.keyAt(i).toString() == sorted[i]);
    ensure(map.indexOf(sorted[i]) == i);
    ensure(map.indexOf(FlexKey(sorted[i])) == i);
    ensure(map.getInt64At(i) == map.getInt64(sorted[i]));
  }
}

void wireContract(Flex flex, String manifest, Uint8List Function(String) load) {
  for (final c in (jsonDecode(manifest) as Map)['cases'] as List) {
    if (c['error'] != null) {
      expectFailure(
        c['error'] as int,
        () => flex.readMap(load(c['file'] as String)),
      );
      continue;
    }
    final m = flex.readMap(load(c['file'] as String));
    checkCollection(m, c['value'] as List);
    checkCollection(flex.readMap(m.toBytes()), c['value'] as List);
  }
}

void checkCollection(Object view, List model) {
  _checkCollection(view, model, false);
  _checkCollection(view, model, true);
}

void _checkCollection(Object view, List model, bool indexed) {
  final values = model[1] as List;
  ensure(
    (view is FlexMap ? view.length : (view as FlexList).length) ==
        values.length,
  );
  for (var i = 0; i < values.length; i++) {
    final key = view is FlexMap ? (values[i] as List)[0] : i;
    final value =
        (view is FlexMap ? (values[i] as List)[1] : values[i]) as List;
    dynamic c = view;
    final at = view is FlexMap ? view.indexOf(key) : i;
    if (view is FlexMap) {
      ensure(at >= 0 && view.indexOf(FlexKey(key as String)) == at);
      ensure(view.typeAt(at) == view.typeOf(key));
      ensure(view.keyAt(at).toString() == key);
    }
    switch (value[0]) {
      case 'n':
        ensure(
          (indexed && view is FlexMap ? view.isNullAt(at) : c.isNull(key))
              as bool,
        );
      case 'b':
        ensure(
          (indexed && view is FlexMap ? view.getBoolAt(at) : c.getBool(key)) ==
              value[1],
        );
      case 'i':
        ensure(
          (indexed && view is FlexMap
                  ? view.getInt64At(at)
                  : c.getInt64(key)) ==
              value[1],
        );
      case 'f':
        ensure(
          (indexed && view is FlexMap
                  ? view.getFloat64At(at)
                  : c.getFloat64(key)) ==
              value[1],
        );
      case 's':
        ensure(
          ((indexed && view is FlexMap
                          ? view.getStringAt(at)
                          : c.getString(key))
                      as FlexString)
                  .toString() ==
              value[1],
        );
      case 'x':
        final actual =
            ((indexed && view is FlexMap
                        ? view.getBytesAt(at)
                        : c.getBytes(key))
                    as FlexBytes)
                .toBytes();
        ensure(actual.length == (value[1] as List).length);
        for (var j = 0; j < actual.length; j++) {
          ensure(actual[j] == (value[1] as List)[j]);
        }
      case 'm':
        _checkCollection(
          (indexed && view is FlexMap ? view.getMapAt(at) : c.getMap(key))
              as FlexMap,
          value,
          indexed,
        );
      case 'l':
        _checkCollection(
          (indexed && view is FlexMap ? view.getListAt(at) : c.getList(key))
              as FlexList,
          value,
          indexed,
        );
      case 'il':
        final actual =
            (indexed && view is FlexMap
                    ? view.getInt64ListAt(at)
                    : c.getInt64List(key))
                as FlexInt64List;
        ensure(actual.length == (value[1] as List).length);
        for (var j = 0; j < actual.length; j++) {
          ensure(actual.get(j) == (value[1] as List)[j]);
        }
      case 'fl':
        final actual =
            (indexed && view is FlexMap
                    ? view.getFloat64ListAt(at)
                    : c.getFloat64List(key))
                as FlexFloat64List;
        ensure(actual.length == (value[1] as List).length);
        for (var j = 0; j < actual.length; j++) {
          ensure(actual.get(j) == (value[1] as List)[j]);
        }
      default:
        throw StateError('model ${value[0]}');
    }
  }
}
