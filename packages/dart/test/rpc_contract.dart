import 'dart:async';
import 'dart:isolate';
import 'dart:convert';
import 'package:flex_bootstrap/flex.dart';
import 'package:flex_bootstrap/flex_bootstrap.dart';

void ensure(bool condition, String message) {
  if (!condition) throw StateError(message);
}

Future<void> rpcError(int code, FutureOr<Object?> Function() body) async {
  try {
    await body();
    throw StateError('Expected RPC error $code');
  } on FlexRpcFailure catch (e) {
    ensure(e.code == code, 'RPC error ${e.code}, expected $code');
  }
}

Future<FlexRpcFailure> rpcFailureDetails(
  int code,
  FutureOr<Object?> Function() body, {
  String? reason,
}) async {
  try {
    await body();
  } on FlexRpcFailure catch (error) {
    ensure(error.code == code, 'Unexpected code: $error');
    ensure(
      error.message.isNotEmpty && error.remoteStackTrace.isNotEmpty,
      'Missing remote details: $error',
    );
    if (reason != null) {
      ensure(error.message.contains(reason), 'Lost reason: $error');
    }
    ensure(
      error.toString().contains(error.remoteStackTrace),
      'Logging lost remote stack',
    );
    return error;
  }
  throw StateError('Expected detailed RPC failure $code');
}

Future<FlexConnection> rpcEventually(Flex flex, String name) async {
  for (var i = 0; i < 300; i++) {
    try {
      return await flex.lookup(name);
    } on FlexRpcFailure {
      await Future<void>.delayed(const Duration(milliseconds: 20));
    }
  }
  throw StateError('RPC service unavailable: $name');
}

Future<void> rpcContract(String? path, {bool native = false}) =>
    _rpcContract(path, native: native).timeout(const Duration(seconds: 45));

Future<void> _rpcContract(String? path, {bool native = false}) async {
  void phase(String name) {
    // This contract is also copied into the Flutter acceptance host.
    // ignore: avoid_print
    if (native) print('FLEX_RPC_CASE $name');
  }

  phase('dart-local');
  final flex = Flex(libraryPath: path), client = Flex(libraryPath: path);
  final args = flex.buildMap((b) {
    b.putInt64('n', 42);
    b.putMap('child', (b) => b.putString('s', 'retained'));
  });
  var entered = 0;
  String? originalThrowStack;
  final reg = await flex.registerCall('dart.rpc', (call) {
    entered++;
    switch (call.method) {
      case 'echo':
        return call.args;
      case 'async':
        return Future<FlexMap>.delayed(
          const Duration(milliseconds: 20),
          () => call.args,
        );
      case 'wait':
        return Future<FlexMap>.delayed(const Duration(milliseconds: 120), () {
          ensure(call.isCanceled, 'Cancellation not visible to handler');
          return call.args;
        });
      case 'throw':
        try {
          throw StateError('unexpected Dart handler 中文😀');
        } catch (_, stack) {
          originalThrowStack = stack.toString();
          rethrow;
        }
      case 'throwAsync':
        return Future<FlexMap>.delayed(
          const Duration(milliseconds: 1),
          () => throw StateError('async Dart failure'),
        );
      case 'customError':
        throw const FlexRpcFailure(
          9001,
          message: 'business reason 中文',
          remoteStackTrace: 'origin-handler:42',
        );
      case 'invalidError':
        throw const FlexRpcFailure(0, message: 'invalid error code');
      case 'pendingError':
        throw const FlexRpcFailure(30, message: 'pending is not terminal');
      case 'longError':
        throw StateError('😀' * 40000);
      default:
        throw FlexRpcFailure.unknownMethod;
    }
  });
  final connection = await client.lookup('dart.rpc');
  final before = entered;
  final posted = connection.call('echo', args);
  ensure(
    posted is Future<FlexMap> && entered == before,
    'Dart handler ran inline',
  );
  final result = await posted;
  ensure(result.getInt64('n') == 42, 'Dart echo');
  final retained = result.getMap('child');
  await rpcError(35, () => connection.call('unknown', args));
  final unexpected = await rpcFailureDetails(
    36,
    () => connection.call('throw', args),
    reason: 'unexpected Dart handler 中文😀',
  );
  ensure(
    unexpected.remoteStackTrace == originalThrowStack,
    'Lost Dart throw-site stack',
  );
  await rpcFailureDetails(
    36,
    () => connection.call('throwAsync', args),
    reason: 'async Dart failure',
  );
  final custom = await rpcFailureDetails(
    9001,
    () => connection.call('customError', args),
    reason: 'business reason 中文',
  );
  ensure(custom.remoteStackTrace == 'origin-handler:42', 'Custom stack lost');
  final forwarding = await flex.registerCall(
    'dart.forward-error',
    (call) => connection.call('customError', call.args),
  );
  final forward = await client.lookup('dart.forward-error');
  final forwarded = await rpcFailureDetails(
    9001,
    () => forward.call('echo', args),
  );
  ensure(
    forwarded.message == custom.message &&
        forwarded.remoteStackTrace == custom.remoteStackTrace,
    'Forward replaced origin',
  );
  await forwarding.unregister();
  await rpcFailureDetails(36, () => connection.call('invalidError', args));
  await rpcFailureDetails(36, () => connection.call('pendingError', args));
  final longError = await rpcFailureDetails(
    36,
    () => connection.call('longError', args),
  );
  ensure(
    utf8.encode(longError.message).length <= 4096 &&
        utf8.encode(longError.remoteStackTrace).length <= 32768,
    'Error detail quota',
  );
  ensure(
    !longError.message.contains('�'),
    'UTF-8 truncation split a character',
  );
  await Future.wait(
    List.generate(
      20,
      (i) =>
          rpcFailureDetails(9001, () => connection.call('customError', args)),
    ),
  );
  final cancel = FlexCancellation();
  final canceled = connection.call('wait', args, cancellation: cancel);
  final checkedCancel = rpcError(31, () => canceled);
  await Future<void>.delayed(const Duration(milliseconds: 5));
  cancel.cancel();
  await checkedCancel;
  await rpcError(
    32,
    () =>
        connection.call('wait', args, timeout: const Duration(milliseconds: 5)),
  );
  await Future<void>.delayed(const Duration(milliseconds: 140));
  final inflight = connection.call('async', args);
  await Future<void>.delayed(const Duration(milliseconds: 2));
  await reg.unregister();
  ensure((await inflight).getInt64('n') == 42, 'Unregister broke inflight');
  await rpcError(33, () => connection.call('echo', args));
  final newReg = await flex.registerCall('dart.rpc', (call) {
    if (call.method == 'echo') return call.args;
    if (call.method == 'async') {
      return Future<FlexMap>.delayed(
        const Duration(milliseconds: 20),
        () => call.args,
      );
    }
    if (call.method == 'throw') throw StateError('unexpected Dart failure');
    throw FlexRpcFailure.unknownMethod;
  });
  await rpcError(33, () => connection.call('echo', args));
  final current = await client.lookup('dart.rpc');
  await Future.wait(
    List.generate(100, (_) => Future.sync(() => current.call('echo', args))),
  );
  if (native) {
    phase('native-sync');
    final sync = await rpcEventually(client, 'platform.rpc');
    final immediate = sync.call('echo', args);
    ensure(immediate is FlexMap, 'Native immediate path lost');
    ensure((await immediate).getInt64('n') == 42, 'Native echo');
    await rpcError(35, () => sync.call('unknown', args));
    await rpcFailureDetails(36, () => sync.call('throw', args));
    await rpcFailureDetails(
      9001,
      () => sync.call('customError', args),
      reason: 'native business reason',
    );
    phase('native-async');
    final async = await rpcEventually(client, 'platform.async');
    await rpcFailureDetails(36, () => async.call('throwAsync', args));
    final future = async.call('echo', args);
    ensure(future is Future<FlexMap>, 'Native async path lost');
    ensure((await future).getInt64('n') == 42, 'Native async echo');
    ensure(
      (await async.call('roundtrip', args)).getInt64('n') == 42,
      'Native→Dart roundtrip',
    );
    await rpcError(
      32,
      () => async.call('echo', args, timeout: const Duration(milliseconds: 2)),
    );
    final cancel = FlexCancellation();
    final pending = async.call('echo', args, cancellation: cancel);
    final checked = rpcError(31, () => pending);
    cancel.cancel();
    await checked;
    phase('native-verify');
    ensure(
      (await async.call('verify', args)).getInt64('n') == 42,
      'Native verification',
    );
    phase('secondary-exit');
    final secondary = await rpcEventually(client, 'dart.secondary.rpc');
    ensure(
      (await secondary.call('echo', args)).getString('engine').toString() ==
          'secondary',
      'Wrong target isolate',
    );
    final exit = rpcError(34, () => secondary.call('hold', args));
    await exit.timeout(const Duration(seconds: 20));
    await rpcError(33, () => secondary.call('echo', args));
  }
  phase('worker-exit');
  await workerExit(path, client, args);
  await newReg.unregister();
  await flex.close();
  ensure(
    retained.getString('s').toString() == 'retained',
    'Subview lost after RPC/context close',
  );
  await client.close();
  final snapshot =
      (await BootstrapBinding(libraryPath: path).command(8)).data as Map;
  ensure(
    (snapshot['rpc'] as Map)['requests'] == 0,
    'Request leak: ${snapshot['rpc']}',
  );
}

Future<void> _worker(List<Object?> input) async {
  final path = input[0] as String?, ready = input[1] as SendPort;
  final flex = Flex(libraryPath: path);
  await flex.registerCall(
    'dart.worker.rpc',
    (call) => call.method == 'hold' ? Completer<FlexMap>().future : call.args,
  );
  ready.send(true);
}

Future<void> workerExit(String? path, Flex client, FlexMap args) async {
  final ready = ReceivePort();
  final isolate = await Isolate.spawn(_worker, [path, ready.sendPort]);
  await ready.first;
  ready.close();
  final connection = await client.lookup('dart.worker.rpc');
  final pending = rpcError(34, () => connection.call('hold', args));
  await Future<void>.delayed(const Duration(milliseconds: 10));
  isolate.kill(priority: Isolate.immediate);
  await pending.timeout(const Duration(seconds: 5));
  await rpcError(33, () => connection.call('echo', args));
  // Explicit replacement/hot restart never rebinds an old connection.
  final restarted = Flex(libraryPath: path);
  await restarted.registerCall('dart.worker.rpc', (call) => call.args);
  await rpcError(33, () => connection.call('echo', args));
  ensure(
    (await (await client.lookup(
          'dart.worker.rpc',
        )).call('echo', args)).getInt64('n') ==
        42,
    'Restart route',
  );
  await restarted.close();
}
