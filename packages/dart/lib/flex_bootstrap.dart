/// Internal platform/bootstrap API. This is not the public Flex RPC API.
library;

import 'dart:async';
import 'dart:convert';
import 'dart:ffi';
import 'dart:isolate';
import 'package:ffi/ffi.dart';
import 'src/library.dart';

final class _Reply extends Struct {
  @Uint32()
  external int code;
  @Uint32()
  external int reserved;
  @Uint64()
  external int handle;
  external Pointer<Uint8> data;
  @Uint64()
  external int length;
}

typedef _CommandN =
    Uint32 Function(
      Pointer<Uint8>,
      Uint32,
      Uint64,
      Pointer<Uint8>,
      Uint64,
      Pointer<_Reply>,
    );

typedef _CommandD =
    int Function(
      Pointer<Uint8>,
      int,
      int,
      Pointer<Uint8>,
      int,
      Pointer<_Reply>,
    );

typedef _InfoN = Uint32 Function(Pointer<Uint8>);

typedef _InfoD = int Function(Pointer<Uint8>);

class BootstrapFailure implements Exception {
  final int code;
  final String message;

  const BootstrapFailure(this.code, this.message);

  @override
  String toString() => 'BootstrapFailure($code): $message';
}

class BootstrapReply {
  final int handle;
  final Object? data;

  const BootstrapReply(this.handle, this.data);
}

class BootstrapBinding {
  final String? libraryPath;
  final List<int> instance;

  BootstrapBinding._(this.libraryPath, this.instance);

  factory BootstrapBinding({String? libraryPath, List<int>? expectedInstance}) {
    final path = libraryPath;
    final lib = openCoreLibrary(path);
    final version = lib.lookupFunction<Uint32 Function(), int Function()>(
      'flex_runtime_abi_version',
    )();
    if (version != 1) throw const BootstrapFailure(19, 'Unsupported ABI');
    final out = calloc<Uint8>(16);
    try {
      final code = lib.lookupFunction<_InfoN, _InfoD>('flex_runtime_info')(out);
      if (code != 0) throw BootstrapFailure(code, 'Core identity unavailable');
      final id = List<int>.of(out.asTypedList(16));
      if (expectedInstance != null &&
          (expectedInstance.length != 16 ||
              !List.generate(
                16,
                (i) => id[i] == expectedInstance[i],
              ).every((x) => x))) {
        throw const BootstrapFailure(19, 'Core instance mismatch');
      }
      return BootstrapBinding._(path, List.unmodifiable(id));
    } finally {
      calloc.free(out);
    }
  }

  /// All potentially blocking native bootstrap/discovery runs on a worker.
  Future<BootstrapReply> command(int op, {int handle = 0, Object? input}) {
    final path = libraryPath, id = instance, payload = jsonEncode(input);
    return _onWorker(path, id, op, handle, payload);
  }

  Future<BootstrapContext> openContext(String label) async {
    final monitor = await _exitMonitor();
    final replyPort = ReceivePort();
    monitor.send(['open', libraryPath, instance, label, replyPort.sendPort]);
    final response = await replyPort.first as List;
    replyPort.close();
    if (response[0] != 0)
      throw BootstrapFailure(response[0] as int, response[1] as String);
    return BootstrapContext._(this, response[1] as int, monitor);
  }
}

// This separate lexical scope prevents accidental capture of finalizable owners.
Future<BootstrapReply> _onWorker(
  String? path,
  List<int> id,
  int op,
  int handle,
  String payload,
) => Isolate.run(() => _execute(path, id, op, handle, payload));

BootstrapReply _execute(
  String? path,
  List<int> id,
  int op,
  int handle,
  String payload,
) {
  final lib = openCoreLibrary(path);
  final command = lib.lookupFunction<_CommandN, _CommandD>('flex_command');
  final release = lib
      .lookupFunction<
        Void Function(Pointer<_Reply>),
        void Function(Pointer<_Reply>)
      >('flex_reply_release');
  final bytes = utf8.encode(payload),
      expected = calloc<Uint8>(16),
      data = calloc<Uint8>(bytes.length + 1),
      out = calloc<_Reply>();
  try {
    expected.asTypedList(16).setAll(0, id);
    data.asTypedList(bytes.length).setAll(0, bytes);
    final code = command(expected, op, handle, data, bytes.length, out);
    final body = utf8.decode(out.ref.data.asTypedList(out.ref.length));
    if (code != 0) throw BootstrapFailure(code, body);
    return BootstrapReply(out.ref.handle, jsonDecode(body));
  } finally {
    release(out);
    calloc.free(expected);
    calloc.free(data);
    calloc.free(out);
  }
}

class BootstrapContext implements Finalizable {
  final BootstrapBinding binding;
  final int _handle;

  /// Binding implementation only.
  int get internalHandle => _handle;

  bool _closed = false;

  BootstrapContext._(this.binding, this._handle, this._monitor) {
    final library = openCoreLibrary(binding.libraryPath);
    _finalizer = _finalizers.putIfAbsent(
      binding.libraryPath,
      () => NativeFinalizer(
        library.lookup<NativeFunction<Void Function(Pointer<Void>)>>(
          'flex_context_finalizer',
        ),
      ),
    );
    _finalizer.attach(
      this,
      Pointer<Void>.fromAddress(_handle),
      detach: _detach,
    );
  }

  final SendPort _monitor;
  late final NativeFinalizer _finalizer;
  final Object _detach = Object();

  Future<BootstrapReply> _command(int op, Object input) {
    if (_closed) throw const BootstrapFailure(6, 'Context has ended');
    return binding.command(op, handle: _handle, input: input);
  }

  Future<Object?> register(String name) async => (await _command(4, name)).data;

  Future<Object?> lookup(String name) async => (await _command(5, name)).data;

  Future<void> unregister(Object endpoint) async {
    await _command(6, endpoint);
  }

  /// Ends an internal language context, not data-memory disposal.
  Future<void> close() async {
    if (_closed) return;
    _closed = true;
    await binding.command(3, handle: _handle);
    _finalizer.detach(_detach);
    _monitor.send(['remove', _handle]);
  }
}

final Map<String?, NativeFinalizer> _finalizers = {};
Future<SendPort>? _monitorFuture;

Future<SendPort> _exitMonitor() => _monitorFuture ??= () async {
  final ready = ReceivePort();
  await Isolate.spawn(_monitorExit, ready.sendPort);
  final port = await ready.first as SendPort;
  Isolate.current.addOnExitListener(port, response: 'exit');
  return port;
}();

void _monitorExit(SendPort ready) {
  final port = ReceivePort();
  final contexts = <int, (String?, List<int>)>{};
  ready.send(port.sendPort);
  port.listen((message) {
    if (message == 'exit') {
      for (final entry in contexts.entries) {
        try {
          _execute(entry.value.$1, entry.value.$2, 3, entry.key, 'null');
        } catch (_) {
          /* Host may already have stopped. */
        }
      }
      contexts.clear();
      port.close();
    } else if (message is List && message[0] == 'open') {
      final path = message[1] as String?,
          id = List<int>.from(message[2] as List),
          reply = message[4] as SendPort;
      try {
        final result = _execute(path, id, 2, 0, jsonEncode(message[3]));
        contexts[result.handle] = (path, id);
        reply.send([0, result.handle]);
      } on BootstrapFailure catch (e) {
        reply.send([e.code, e.message]);
      } catch (_) {
        reply.send([16, 'Context initialization failed']);
      }
    } else if (message is List && message[0] == 'add') {
      contexts[message[3] as int] = (
        message[1] as String?,
        List<int>.from(message[2] as List),
      );
    } else if (message is List && message[0] == 'remove') {
      contexts.remove(message[1]);
    }
  });
}
