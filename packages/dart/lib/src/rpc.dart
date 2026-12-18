part of '../flex.dart';

/// Stable local RPC failure. No request, session or transport identifiers.
class FlexRpcFailure implements Exception {
  final int code;

  final String? _message;

  /// Stack captured by the remote handler; independent of the local catch stack.
  final String remoteStackTrace;

  const FlexRpcFailure(this.code, {String? message, this.remoteStackTrace = ''})
    : _message = message;

  String get message =>
      _message ??
      const {
        1: 'InvalidConfig',
        6: 'RegistryUnavailable',
        10: 'DuplicateService',
        11: 'ServiceNotFound',
        12: 'EndpointGone',
        13: 'ResourceExhausted',
        14: 'DeadlineExceeded',
        15: 'ShuttingDown',
        19: 'AbiOrCoreMismatch',
        31: 'Canceled',
        32: 'DeadlineExceeded',
        33: 'EndpointGone',
        34: 'ContextClosed',
        35: 'UnknownMethod',
        36: 'HandlerFailure',
        37: 'PeerUnavailable',
        38: 'OutcomeUnknown',
        39: 'InvocationModeMismatch',
        40: 'StreamClosed',
      }[code] ??
      'RuntimeFailure';

  @override
  String toString() =>
      'FlexRpcFailure($message, $code)${remoteStackTrace.isEmpty ? '' : '\nRemote stack:\n$remoteStackTrace'}';

  static const unknownMethod = FlexRpcFailure(35);
}

class FlexCancellation {
  bool _canceled = false;
  final Set<void Function()> _listeners = {};

  bool get isCanceled => _canceled;

  void cancel() {
    if (_canceled) return;
    _canceled = true;
    for (final f in List.of(_listeners)) {
      f();
    }
    _listeners.clear();
  }
}

final class FlexCall {
  final String method;
  final FlexMap args;
  final _RpcClient _client;
  final int _request;

  FlexCall._(this.method, this.args, this._client, this._request);

  bool get isCanceled => _client._op(9, _request).$1 != 0;
}

final class Registration {
  final _RpcClient _client;
  final boot.BootstrapReply _endpoint;
  bool _withdrawn = false;

  Registration._(this._client, this._endpoint);

  Future<void> unregister() async {
    if (_withdrawn) return;
    await _client.context.binding.command(
      6,
      handle: _client.context.internalHandle,
      input: _endpoint.data,
    );
    _withdrawn = true;
    // An invocation already acquired by Core may still arrive after withdrawal.
    // Keep its handler until all posted invocation events have drained.
  }
}

final class FlexConnection implements Finalizable {
  final _RpcClient _client;
  final int _token;

  FlexConnection._(this._client, this._token) {
    _client._connectionFinalizer.attach(
      this,
      Pointer<Void>.fromAddress(_token),
    );
  }

  Future<FlexStream> openStream(
    String method,
    FlexMap args, {
    Duration? timeout,
  }) => _client.openStream(_token, method, args, timeout);

  FutureOr<FlexMap> call(
    String method,
    FlexMap args, {
    Duration? timeout,
    FlexCancellation? cancellation,
  }) => _client.call(_token, method, args, timeout, cancellation);
}

final class _RpcEvent extends Struct {
  @Uint64()
  external int request;
  @Uint64()
  external int registration;
  @Uint64()
  external int args;
  @Uint32()
  external int kind;
  @Uint32()
  external int length;
}

typedef _RpcN =
    Uint32 Function(
      Uint32,
      Uint64,
      Uint64,
      Uint64,
      Pointer<Uint8>,
      Uint32,
      Pointer<Uint64>,
    );

typedef _RpcD =
    int Function(int, int, int, int, Pointer<Uint8>, int, Pointer<Uint64>);

final class _Waiter {
  final Completer<FlexMap> completer = Completer<FlexMap>();
  final FlexCancellation? cancellation;
  final void Function() cancel;

  _Waiter(this.cancellation, this.cancel);

  void detach() => cancellation?._listeners.remove(cancel);
}

final class _RpcClient {
  final Flex flex;
  final boot.BootstrapContext context;
  final ReceivePort _port = ReceivePort();
  final Map<int, FutureOr<FlexMap> Function(FlexCall)> _handlers = {};
  final Map<int, _Waiter> _waiters = {};
  final Map<int, Future<void> Function(FlexCall, FlexOutput)> _streamHandlers =
      {};
  final Map<int, FlexStream> _streams = {};
  final Map<int, FlexOutput> _outputs = {};
  bool _closed = false;
  late final _RpcD _native = flex._core.library.lookupFunction<_RpcN, _RpcD>(
    'flex_rpc',
  );
  late final _event = flex._core.library
      .lookupFunction<
        Uint32 Function(
          Uint64,
          Uint64,
          Pointer<_RpcEvent>,
          Pointer<Uint8>,
          Uint64,
        ),
        int Function(int, int, Pointer<_RpcEvent>, Pointer<Uint8>, int)
      >('flex_rpc_event');
  late final _connectionFinalizer = NativeFinalizer(
    flex._core.library.lookup('flex_rpc_connection_finalizer'),
  );

  _RpcClient._(this.flex, this.context) {
    final attach = flex._core.library
        .lookupFunction<
          Uint32 Function(Uint64, UintPtr, Uint64, Uint32),
          int Function(int, int, int, int)
        >('flex_rpc_attach');
    final code = attach(
      context.internalHandle,
      NativeApi.postCObject.address,
      _port.sendPort.nativePort,
      1,
    );
    if (code != 0) {
      _port.close();
      throw FlexRpcFailure(code);
    }
    _port.listen((_) => _drain());
  }

  static Future<_RpcClient> open(Flex flex) async {
    final context = await boot.BootstrapBinding(
      libraryPath: flex._path,
    ).openContext('dart.rpc');
    try {
      return _RpcClient._(flex, context);
    } catch (_) {
      await context.close();
      rethrow;
    }
  }

  (int, int) _op(int op, int a, [int b = 0, int c = 0, String? text]) {
    final bytes = text == null ? null : _encode(text, key: true);
    if (bytes != null && bytes.length > 0xffffffff)
      throw const FlexRpcFailure(1);
    final p = bytes == null ? nullptr : calloc<Uint8>(bytes.length + 1),
        out = calloc<Uint64>();
    try {
      if (bytes != null) p.asTypedList(bytes.length).setAll(0, bytes);
      final code = _native(op, a, b, c, p, bytes?.length ?? 0, out);
      return (code, out.value);
    } finally {
      if (p != nullptr) calloc.free(p);
      calloc.free(out);
    }
  }

  int _checked(int op, int a, [int b = 0, int c = 0, String? text]) {
    final r = _op(op, a, b, c, text);
    if (r.$1 != 0) throw FlexRpcFailure(r.$1);
    return r.$2;
  }

  Future<Registration> registerCall(
    String name,
    FutureOr<FlexMap> Function(FlexCall) handler,
  ) => _register(name, handler, null);

  Future<Registration> registerStream(
    String name,
    Future<void> Function(FlexCall, FlexOutput) handler,
  ) => _register(name, null, handler);

  Future<Registration> _register(
    String name,
    FutureOr<FlexMap> Function(FlexCall)? handler,
    Future<void> Function(FlexCall, FlexOutput)? streamHandler,
  ) async {
    if (_closed) throw const FlexRpcFailure(34);
    final token = _checked(
      1,
      context.internalHandle,
      streamHandler == null ? 0 : 1,
    );
    if (handler != null) _handlers[token] = handler;
    if (streamHandler != null) _streamHandlers[token] = streamHandler;
    try {
      final e = await context.binding.command(
        10,
        handle: context.internalHandle,
        input: {'name': name, 'registration': token},
      );
      return Registration._(this, e);
    } catch (error) {
      _handlers.remove(token);
      _streamHandlers.remove(token);
      _op(2, context.internalHandle, token);
      if (error is boot.BootstrapFailure) throw FlexRpcFailure(error.code);
      rethrow;
    }
  }

  Future<FlexConnection> lookup(String name) async {
    if (_closed) throw const FlexRpcFailure(34);
    late final boot.BootstrapReply e;
    try {
      e = await context.binding.command(
        11,
        handle: context.internalHandle,
        input: name,
      );
    } on boot.BootstrapFailure catch (error) {
      throw FlexRpcFailure(_closed ? 34 : error.code);
    }
    if (_closed) {
      _op(3, e.handle);
      throw const FlexRpcFailure(34);
    }
    return FlexConnection._(this, e.handle);
  }

  Future<FlexStream> openStream(
    int connection,
    String method,
    FlexMap args,
    Duration? timeout,
  ) async {
    if (_closed) throw const FlexRpcFailure(34);
    final ms = timeout?.inMilliseconds ?? 0;
    if (method.isEmpty ||
        method.contains('\u0000') ||
        utf8.encode(method).length > flex._core.resourceLimits()[6] ||
        ms < 0 ||
        ms > flex._core.resourceLimits()[7])
      throw const FlexRpcFailure(1);
    _sameCore(args);
    final token = args._rpcToken();
    late final int request;
    try {
      request = _checked(11, context.internalHandle, connection, token);
    } finally {
      flex._core.release(token);
    }
    final stream = FlexStream._(this, request, method);
    _streams[request] = stream;
    final configured = _op(12, request, ms, 0, method);
    if (configured.$1 != 0) {
      _op(8, request);
    }
    return stream._ready.future;
  }

  FutureOr<FlexMap> call(
    int connection,
    String method,
    FlexMap args,
    Duration? timeout,
    FlexCancellation? cancellation,
  ) {
    if (_closed) throw const FlexRpcFailure(34);
    if (cancellation?.isCanceled ?? false) throw const FlexRpcFailure(31);
    final ms = timeout == null ? 0 : timeout.inMilliseconds;
    if (timeout != null && (ms <= 0 || ms > flex._core.resourceLimits()[7]))
      throw const FlexRpcFailure(1);
    // Submaps are exported as map views; the data owner remains alive across FFI.
    _sameCore(args);
    final token = args._rpcToken();
    late final int request;
    try {
      request = _checked(4, context.internalHandle, connection, token);
    } finally {
      flex._core.release(token);
    }
    late final bool asynchronous;
    try {
      asynchronous = _checked(5, request, ms, 0, method) == 1;
    } catch (_) {
      _op(8, request);
      _op(6, request);
      rethrow;
    }
    final result = asynchronous ? (30, 0) : _op(6, request);
    if (result.$1 == 0) return FlexMap._(_root(_Owner(flex._core, result.$2)));
    if (result.$1 != 30) throw _failure(result);
    final waiter = _Waiter(cancellation, () => _op(8, request));
    _waiters[request] = waiter;
    cancellation?._listeners.add(waiter.cancel);
    return waiter.completer.future;
  }

  void _drain() {
    if (_closed) return;
    final p = calloc<_RpcEvent>();
    final capacity = flex._core.resourceLimits()[6],
        methodBytes = calloc<Uint8>(flex._core.resourceLimits()[6]);
    try {
      while (true) {
        final status = _event(
          context.internalHandle,
          0,
          p,
          methodBytes,
          capacity,
        );
        if (status == 34) {
          unawaited(close());
          return;
        }
        if (status != 0) throw FlexRpcFailure(status);
        if (p.ref.kind == 0) break;
        final e = p.ref, request = e.request;
        if (e.kind == 3) {
          _handlers.remove(e.registration);
          _streamHandlers.remove(e.registration);
          continue;
        }
        if (e.kind == 8) {
          _streams[request]?._ready.complete(_streams[request]);
          continue;
        }
        if (e.kind == 6) {
          _outputs[request]?._accepted();
          continue;
        }
        if (e.kind == 7) {
          _outputs.remove(request)?._stop();
          continue;
        }
        if (e.kind == 5) {
          final map = FlexMap._(_root(_Owner(flex._core, e.args)));
          _streams[request]?._accept(map);
          _op(15, request);
          continue;
        }
        if (e.kind == 4) {
          _op(10, request);
          final args = FlexMap._(_root(_Owner(flex._core, e.args)));
          final method = utf8.decode(methodBytes.asTypedList(e.length));
          final handler = _streamHandlers[e.registration];
          final output = FlexOutput._(this, request);
          _outputs[request] = output;
          unawaited(
            Future<void>.sync(() {
              if (handler == null) throw const FlexRpcFailure(33);
              if (_op(9, request).$1 != 0) {
                output._stop();
                throw const FlexRpcFailure(40);
              }
              return handler(FlexCall._(method, args, this, request), output);
            }).then<void>(
              (_) {
                output._stop();
                _outputs.remove(request);
                _op(17, request);
              },
              onError: (Object error, StackTrace stack) {
                output._stop();
                _outputs.remove(request);
                _fail(request, error, stack);
              },
            ),
          );
          continue;
        }
        if (e.kind == 2) {
          final stream = _streams.remove(request);
          if (stream != null) {
            final result = _op(6, request);
            stream._finish(result.$1 == 0 ? null : _failure(result));
            continue;
          }
          final waiter = _waiters.remove(request);
          if (waiter == null) continue;
          waiter.detach();
          final result = _op(6, request);
          if (result.$1 == 0) {
            waiter.completer.complete(
              FlexMap._(_root(_Owner(flex._core, result.$2))),
            );
          } else {
            waiter.completer.completeError(_failure(result));
          }
        } else {
          final handler = _handlers[e.registration];
          _op(10, request);
          final args = FlexMap._(_root(_Owner(flex._core, e.args)));
          final method = utf8.decode(methodBytes.asTypedList(e.length));
          try {
            if (handler == null) throw const FlexRpcFailure(33);
            final result = handler(FlexCall._(method, args, this, request));
            if (result is Future<FlexMap>) {
              unawaited(
                result.then<void>(
                  (map) {
                    try {
                      _complete(request, map);
                    } catch (error, stack) {
                      _fail(request, error, stack);
                    }
                  },
                  onError: (Object err, StackTrace st) =>
                      _fail(request, err, st),
                ),
              );
            } else {
              _complete(request, result);
            }
          } catch (err, stack) {
            _fail(request, err, stack);
          }
        }
      }
    } finally {
      calloc.free(methodBytes);
      calloc.free(p);
    }
  }

  void _sameCore(FlexMap map) {
    final a = flex._core.instance, b = map._n.owner.core.instance;
    for (var i = 0; i < 16; i++) {
      if (a[i] != b[i]) throw const FlexRpcFailure(19);
    }
  }

  void _complete(int request, FlexMap map) {
    _sameCore(map);
    final token = map._rpcToken();
    try {
      _checked(7, request, 0, token);
    } finally {
      flex._core.release(token);
    }
  }

  FlexRpcFailure _failure((int, int) result) {
    if (result.$2 == 0) return FlexRpcFailure(result.$1);
    final map = FlexMap._(_root(_Owner(flex._core, result.$2)));
    return FlexRpcFailure(
      result.$1,
      message: map.getString('message').toString(),
      remoteStackTrace: map.getString('stackTrace').toString(),
    );
  }

  // Bounded UTF-8 conversion also repairs malformed surrogate sequences in an
  // exception's user-provided toString. Never cuts a multibyte character.
  String _errorText(String text, int limit) {
    final bytes = <int>[];
    for (final rune in text.runes) {
      final unit = utf8.encode(String.fromCharCode(rune));
      if (bytes.length + unit.length > limit) break;
      bytes.addAll(unit);
    }
    return utf8.decode(bytes);
  }

  void _fail(int request, Object error, StackTrace stack) {
    final requested = error is FlexRpcFailure ? error.code : 36;
    final code = requested > 0 && requested <= 0xffffffff && requested != 30
        ? requested
        : 36;
    try {
      final limits = flex._core.resourceLimits();
      String message;
      try {
        message = error is FlexRpcFailure ? error.message : error.toString();
      } catch (_) {
        message = 'HandlerFailure (exception formatting failed)';
      }
      final trace = error is FlexRpcFailure && error.remoteStackTrace.isNotEmpty
          ? error.remoteStackTrace
          : stack.toString();
      final details = flex.buildMap((b) {
        b.putString('message', _errorText(message, limits[11]));
        b.putString('stackTrace', _errorText(trace, limits[12]));
      });
      final token = details._rpcToken();
      try {
        if (_op(7, request, code, token).$1 == 0) return;
      } finally {
        flex._core.release(token);
      }
    } catch (_) {
      /* Preserve completion even when error encoding exhausts a quota. */
    }
    _op(7, request, code);
  }

  Future<void> close() async {
    if (_closed) return;
    _closed = true;
    _port.close();
    for (final w in _waiters.values) {
      w.detach();
      w.completer.completeError(const FlexRpcFailure(34));
    }
    _waiters.clear();
    _handlers.clear();
    _streamHandlers.clear();
    for (final stream in _streams.values) {
      stream._finish(const FlexRpcFailure(34));
    }
    _streams.clear();
    for (final output in _outputs.values) {
      output._stop();
    }
    _outputs.clear();
    await context.close();
  }
}

extension _RpcMap on FlexMap {
  int _rpcToken() {
    // Existing data ABI selects a view without re-encoding nested maps.
    final out = calloc<Uint64>(), select = calloc<_Select>();
    try {
      // A root token already describes its native view. For a nested Dart view,
      // export a standalone root using the existing typed data exporter.
      final root = _root(_n.owner);
      if (root.at == _n.at && root.kind == _n.kind) {
        final retain = _n.owner.core.library
            .lookupFunction<
              Uint32 Function(Uint64, Pointer<Uint64>),
              int Function(int, Pointer<Uint64>)
            >('flex_data_retain');
        _check(retain(_n.owner.handle, out));
        return out.value;
      }
      final owner = _n.owner.core.read(toBytes(), 6).owner;
      final retain = owner.core.library
          .lookupFunction<
            Uint32 Function(Uint64, Pointer<Uint64>),
            int Function(int, Pointer<Uint64>)
          >('flex_data_retain');
      _check(retain(owner.handle, out));
      return out.value;
    } finally {
      calloc.free(out);
      calloc.free(select);
    }
  }
}
