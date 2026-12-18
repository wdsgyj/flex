part of '../flex.dart';

/// One broadcast RPC session. Subscription cancellation does not close it.
final class FlexStream {
  final _RpcClient _client;
  final int _request;
  final String _method;
  final _ready = Completer<FlexStream>();
  final _done = Completer<void>();
  late final StreamController<FlexMap> _controller;
  late final Stream<FlexMap> messages = _StreamMessages(this);
  bool _started = false, _closed = false, _ended = false;

  FlexStream._(this._client, this._request, this._method) {
    _controller = StreamController<FlexMap>.broadcast(onListen: _start);
    // A caller may observe only messages or only done without unhandled errors.
    unawaited(_done.future.then<void>((_) {}, onError: (Object _) {}));
  }

  Future<void> get done => _done.future;

  void _start() {
    if (_started || _ended || _closed) return;
    _started = true;
    scheduleMicrotask(() {
      if (!_closed && !_ended) _client._op(13, _request, 0, 0, _method);
    });
  }

  void _accept(FlexMap map) {
    if (!_ended && !_closed) _controller.add(map);
  }

  void _finish(FlexRpcFailure? error) {
    if (_ended) return;
    _ended = true;
    if (!_ready.isCompleted) {
      if (error == null) {
        _ready.complete(this);
      } else {
        _ready.completeError(error);
      }
    }
    if (error == null) {
      _done.complete();
    } else {
      _done.completeError(error);
      _controller.addError(error);
    }
    unawaited(_controller.close());
  }

  /// Ends this session. It does not wait for an uncooperative producer.
  void close() {
    if (_closed) return;
    _closed = true;
    _client._op(8, _request);
  }
}

final class _StreamMessages extends Stream<FlexMap> {
  final FlexStream stream;

  _StreamMessages(this.stream);

  @override
  bool get isBroadcast => true;

  @override
  StreamSubscription<FlexMap> listen(
    void Function(FlexMap)? onData, {
    Function? onError,
    void Function()? onDone,
    bool? cancelOnError,
  }) {
    if (stream._closed) {
      return Stream<FlexMap>.error(const FlexRpcFailure(40)).listen(
        onData,
        onError: onError,
        onDone: onDone,
        cancelOnError: cancelOnError,
      );
    }
    // Broadcast controllers do not replay errors to late subscribers.
    if (stream._ended) {
      return Stream<FlexMap>.multi((controller) async {
        try {
          await stream.done;
        } catch (error, stack) {
          controller.addError(error, stack);
        }
        controller.close();
      }, isBroadcast: true).listen(
        onData,
        onError: onError,
        onDone: onDone,
        cancelOnError: cancelOnError,
      );
    }
    return stream._controller.stream.listen(
      onData,
      onError: onError,
      onDone: onDone,
      cancelOnError: cancelOnError,
    );
  }
}

/// Valid only for the async handler's lifetime. Await all sends before returning.
final class FlexOutput {
  final _RpcClient _client;
  final int _request;
  Future<void> _tail = Future<void>.value();
  Completer<void>? _ack;
  bool _active = true;
  int _pending = 0;
  final int _limit;

  FlexOutput._(this._client, this._request)
    : _limit = _client.flex._core.resourceLimits()[13];

  Future<void> send(FlexMap map) {
    if (!_active) return Future.error(const FlexRpcFailure(40));
    if (_pending >= _limit) return Future.error(const FlexRpcFailure(13));
    _pending++;
    final next = _tail
        .then((_) async {
          if (!_active) throw const FlexRpcFailure(40);
          _client._sameCore(map);
          final ack = Completer<void>();
          _ack = ack;
          final token = map._rpcToken();
          try {
            final result = _client._op(14, _request, 0, token);
            if (result.$1 != 0) throw FlexRpcFailure(result.$1);
          } finally {
            _client.flex._core.release(token);
          }
          await ack.future;
        })
        .whenComplete(() {
          _ack = null;
          _pending--;
        });
    _tail = next.then<void>((_) {}, onError: (Object _) {});
    return next;
  }

  void _accepted() {
    final ack = _ack;
    if (ack != null && !ack.isCompleted) ack.complete();
  }

  void _stop() {
    _active = false;
    final ack = _ack;
    if (ack != null && !ack.isCompleted)
      ack.completeError(const FlexRpcFailure(40));
  }
}
