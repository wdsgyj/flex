/// Immutable structured data backed by the shared Flex Core.
library;

import 'dart:async';
import 'dart:convert';
import 'dart:ffi';
import 'dart:isolate';
import 'flex_bootstrap.dart' as boot;
import 'src/library.dart';
import 'dart:typed_data';
import 'package:ffi/ffi.dart';
part 'src/data_ffi.dart';
part 'src/data_views.dart';
part 'src/data_builders.dart';
part 'src/data_writer.dart';
part 'src/rpc.dart';
part 'src/stream.dart';
part 'src/debug.dart';
part 'src/runtime.dart';

enum FlexType {
  nullValue,
  boolValue,
  int64,
  float64,
  string,
  bytes,
  map,
  list,
  int64List,
  float64List,
}

class FlexFailure implements Exception {
  final int code;

  const FlexFailure(this.code);

  @override
  String toString() => 'FlexFailure($code)';
}

void _check(int code) {
  if (code != 0) throw FlexFailure(code);
}

final class FlexKey {
  final Uint8List _bytes;

  FlexKey(String value) : _bytes = _encode(value, key: true);
}

void _validate(String s, {bool key = false, int? maxBytes}) {
  var length = 0;
  for (var i = 0; i < s.length; i++) {
    final c = s.codeUnitAt(i);
    if (key && c == 0) throw const FlexFailure(25);
    if (c >= 0xd800 && c <= 0xdbff) {
      if (++i >= s.length ||
          s.codeUnitAt(i) < 0xdc00 ||
          s.codeUnitAt(i) > 0xdfff)
        throw const FlexFailure(25);
      length += 4;
    } else if (c >= 0xdc00 && c <= 0xdfff) {
      throw const FlexFailure(25);
    } else {
      length += c < 128
          ? 1
          : c < 2048
          ? 2
          : 3;
    }
    if (maxBytes != null && length > maxBytes) throw const FlexFailure(13);
  }
}

void _invoke(Function callback, Object builder) {
  final result = (callback as dynamic)(builder);
  if (result is Future) {
    // The callback is already rejected synchronously. Consume late errors from
    // its forbidden continuation without leaking an unhandled asynchronous error.
    unawaited(result.then<void>((_) {}, onError: (Object _, StackTrace __) {}));
    throw const FlexFailure(28);
  }
}

Uint8List _encode(String s, {bool key = false, int? maxBytes}) {
  _validate(s, key: key, maxBytes: maxBytes);
  return utf8.encode(s);
}

/// One adapter per isolate is sufficient; every adapter uses the process Core.
/// Android loads the fixed library internally; Apple uses the embedded framework.
/// [libraryPath] is only needed for standalone CLI hosts without an embedded Core.
final class Flex {
  final _Core _core;
  final String? _path;
  Future<_RpcClient>? _rpc;
  bool _rpcClosed = false;

  Flex({String? libraryPath})
    : _path = libraryPath,
      _core = _Core(openCoreLibrary(libraryPath));

  Future<_RpcClient> get _client {
    if (_rpcClosed) return Future.error(const FlexRpcFailure(34));
    return _rpc ??= _RpcClient.open(this).catchError((Object error) {
      _rpc = null;
      if (error is boot.BootstrapFailure) throw FlexRpcFailure(error.code);
      throw error;
    });
  }

  FlexRuntime get runtime => FlexRuntime(libraryPath: _path);

  FlexDebug get debug => FlexDebug._(_path);

  Future<Registration> registerCall(
    String name,
    FutureOr<FlexMap> Function(FlexCall) handler,
  ) async => (await _client).registerCall(name, handler);

  Future<Registration> registerStream(
    String name,
    Future<void> Function(FlexCall, FlexOutput) handler,
  ) async => (await _client).registerStream(name, handler);

  Future<FlexConnection> lookup(String name) async =>
      (await _client).lookup(name);

  Future<void> close() async {
    _rpcClosed = true;
    final rpc = _rpc;
    if (rpc != null) await (await rpc).close();
  }

  /// Initial encoded byte capacity for this build, including nested containers.
  /// Must be positive and within runtime quotas; grows automatically if needed.
  FlexMap buildMap(
    void Function(FlexMapBuilder) build, {
    int initialCapacity = 256,
  }) => FlexMap._(
    _core.build(
      6,
      (b) => _invoke(build, b as FlexMapBuilder),
      initialCapacity: initialCapacity,
    ),
  );

  /// Same reservation semantics as [buildMap].
  FlexList buildList(
    void Function(FlexListBuilder) build, {
    int initialCapacity = 256,
  }) => FlexList._(
    _core.build(
      7,
      (b) => _invoke(build, b as FlexListBuilder),
      initialCapacity: initialCapacity,
    ),
  );

  FlexMap readMap(Uint8List bytes) => FlexMap._(_core.read(bytes, 6));

  FlexList readList(Uint8List bytes) => FlexList._(_core.read(bytes, 7));
}
