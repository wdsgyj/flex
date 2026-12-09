part of '../flex.dart';

final class _Session {
  Object? error;
  StackTrace? stack;

  void fail(Object e, StackTrace st) {
    if (error == null) {
      error = e;
      stack = st;
    }
  }
}

sealed class _Builder {
  final _Writer writer;
  final _WF frame;

  _Session get session => writer.session;

  bool active = true;

  _Builder(this.writer, this.frame);

  void edit(String? key, _WV Function() f) {
    if (!active) throw const FlexFailure(27);
    if (session.error case final Object error)
      Error.throwWithStackTrace(error, session.stack!);
    try {
      final k = writer.prepare(frame, key);
      frame.entries.add(_WE(k, f()));
    } catch (e, st) {
      session.fail(e, st);
      rethrow;
    }
  }

  void scalar(String? key, int type, Object? value) => edit(
    key,
    () => switch (type) {
      0 => const _WV(0, 0, 1),
      1 => _WV(26, (value as bool) ? 1 : 0, 1),
      2 => _WV(1, value as int, _iw(value)),
      3 => _WV(3, 0, writer.floatWidth(value as double), value),
      _ => throw const FlexFailure(20),
    },
  );

  void blob(String? key, Object value, bool string) => edit(key, () {
    if (string)
      return writer.blob(
        _encode(value as String, maxBytes: writer.limits[0]),
        true,
      );
    final b = value as List<int>;
    if (b.length > writer.limits[0]) throw const FlexFailure(13);
    if (b is! Uint8List && b.any((x) => x < 0 || x > 255))
      throw const FlexFailure(20);
    return writer.blob(b, false);
  });

  void numbers(String? key, List<num> values, bool floating) =>
      edit(key, () => writer.numbers(values, floating));

  void nested(String? key, int kind, void Function(_Builder) f) =>
      edit(key, () {
        final frame = writer.start(kind);
        final b = kind == 6
            ? FlexMapBuilder._(writer, frame)
            : FlexListBuilder._(writer, frame);
        try {
          f(b);
          if (session.error case final Object error)
            Error.throwWithStackTrace(error, session.stack!);
          return writer.finish(frame);
        } finally {
          b.active = false;
        }
      });
}

final class FlexMapBuilder extends _Builder {
  FlexMapBuilder._(super.writer, super.frame);

  void putNull(String key) => scalar(key, 0, null);

  void putBool(String key, bool value) => scalar(key, 1, value);

  void putInt64(String key, int value) => scalar(key, 2, value);

  void putFloat64(String key, double value) => scalar(key, 3, value);

  void putString(String key, String value) => blob(key, value, true);

  void putBytes(String key, List<int> value) => blob(key, value, false);

  void putInt64List(String key, List<int> value) => numbers(key, value, false);

  void putFloat64List(String key, List<double> value) =>
      numbers(key, value, true);

  void putMap(String key, void Function(FlexMapBuilder) build) =>
      nested(key, 6, (b) => _invoke(build, b as FlexMapBuilder));

  void putList(String key, void Function(FlexListBuilder) build) =>
      nested(key, 7, (b) => _invoke(build, b as FlexListBuilder));
}

final class FlexListBuilder extends _Builder {
  FlexListBuilder._(super.writer, super.frame);

  void addNull() => scalar(null, 0, null);

  void addBool(bool value) => scalar(null, 1, value);

  void addInt64(int value) => scalar(null, 2, value);

  void addFloat64(double value) => scalar(null, 3, value);

  void addString(String value) => blob(null, value, true);

  void addBytes(List<int> value) => blob(null, value, false);

  void addInt64List(List<int> value) => numbers(null, value, false);

  void addFloat64List(List<double> value) => numbers(null, value, true);

  void addMap(void Function(FlexMapBuilder) build) =>
      nested(null, 6, (b) => _invoke(build, b as FlexMapBuilder));

  void addList(void Function(FlexListBuilder) build) =>
      nested(null, 7, (b) => _invoke(build, b as FlexListBuilder));
}
