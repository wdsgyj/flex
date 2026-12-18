import 'dart:async';
import 'package:flex_bootstrap/flex.dart';

void checkStream(bool value, String reason) {
  if (!value) throw StateError(reason);
}

Future<void> streamFailure(int code, FutureOr<void> Function() body) async {
  try {
    await body();
  } on FlexRpcFailure catch (error) {
    checkStream(error.code == code, 'expected $code, got $error');
    return;
  }
  throw StateError('expected stream failure $code');
}

Future<void> streamContract(String? library, {String? platform}) async {
  final server = Flex(libraryPath: library),
      caller = Flex(libraryPath: library);
  final args = server.buildMap((b) => b.putInt64('n', 42));
  var runs = 0;
  FlexOutput? escaped;
  Completer<void>? gate;
  final registration = await server.registerStream('dart.stream', (
    call,
    output,
  ) async {
    runs++;
    escaped = output;
    if (call.method == 'hold') {
      await gate!.future;
    }
    if (call.method == 'empty') return;
    if (call.method == 'throw') throw StateError('stream producer origin');
    if (call.method == 'concurrent') {
      await Future.wait(List.generate(12, (_) => output.send(call.args)));
      return;
    }
    if (call.method == 'quota') {
      final sends = List.generate(65, (_) => output.send(call.args));
      await Future.wait(
        sends.map(
          (f) => f.then(
            (_) => 0,
            onError: (Object e) => (e as FlexRpcFailure).code,
          ),
        ),
      );
      return;
    }
    for (var i = 0; i < 3; i++) {
      await output.send(server.buildMap((b) => b.putInt64('n', i)));
      if (gate != null) await gate.future;
    }
  });
  final connection = await caller.lookup('dart.stream');
  await streamFailure(39, () async {
    await connection.call('normal', args);
  });
  await streamFailure(10, () async {
    await caller.registerCall('dart.stream', (c) => c.args);
  });
  final idle = await connection.openStream('normal', args);
  await Future<void>.delayed(Duration.zero);
  checkStream(runs == 0, 'open must be lazy');
  idle.close();
  idle.close();
  await streamFailure(31, () => idle.done);
  await streamFailure(40, () => idle.messages.drain<void>());
  checkStream(runs == 0, 'close before first listener started a handler');
  final timed = await connection.openStream(
    'normal',
    args,
    timeout: const Duration(milliseconds: 5),
  );
  await streamFailure(32, () => timed.done);
  await streamFailure(32, () => timed.messages.drain<void>());
  checkStream(runs == 0, 'deadline before subscription started a handler');
  for (final method in ['normal', 'concurrent', 'empty', 'quota']) {
    final stream = await connection.openStream(method, args);
    final received = <FlexMap>[];
    final first = stream.messages.listen(received.add);
    final receivedDone = first.asFuture<void>();
    await stream.done;
    await receivedDone;
    checkStream(
      received.length ==
          (method == 'empty'
              ? 0
              : method == 'concurrent'
              ? 12
              : method == 'quota'
              ? 64
              : 3),
      'stream count $method',
    );
    if (method == 'normal') {
      checkStream(
        received.map((m) => m.getInt64('n')).join(',') == '0,1,2',
        'stream order',
      );
    }
    checkStream(
      (await stream.messages.toList()).isEmpty,
      'must not replay data',
    );
    if (received.isNotEmpty) {
      checkStream(received.first.getInt64('n') >= 0, 'retained map invalid');
    }
  }
  await streamFailure(40, () => escaped!.send(args));
  final failed = await connection.openStream('throw', args);
  final errors = <Object>[];
  final failedSub = failed.messages.listen((_) {}, onError: errors.add);
  await streamFailure(36, () => failed.done);
  await Future<void>.delayed(Duration.zero);
  checkStream(
    errors.length == 1 &&
        (errors.single as FlexRpcFailure).remoteStackTrace.isNotEmpty &&
        (errors.single as FlexRpcFailure).message.contains(
          'stream producer origin',
        ),
    'producer error detail',
  );
  await streamFailure(36, () => failed.messages.drain<void>());
  await failedSub.cancel();
  // Standard broadcast: two listeners, cancel both, then resume listening without replay or restart.
  gate = Completer<void>();
  final broadcast = await connection.openStream('normal', args);
  final firstMessage = Completer<void>();
  final a = <int>[], b = <int>[];
  final sa = broadcast.messages.listen((m) {
    a.add(m.getInt64('n'));
    if (!firstMessage.isCompleted) firstMessage.complete();
  });
  final sb = broadcast.messages.listen((m) => b.add(m.getInt64('n')));
  await firstMessage.future;
  await Future<void>.delayed(Duration.zero);
  await sa.cancel();
  await sb.cancel();
  checkStream(a.length == 1 && b.length == 1, 'broadcast mismatch');
  final before = runs;
  gate.complete();
  gate = null;
  await broadcast.done;
  checkStream(runs == before, 'canceling all listeners restarted producer');
  checkStream(
    (await broadcast.messages.toList()).isEmpty,
    'late listener replay',
  );
  // Listener exceptions are local to their Zone and cannot fail the producer.
  final zoneError = Completer<void>();
  final stable = await connection.openStream('normal', args);
  runZonedGuarded(
    () {
      stable.messages.listen((_) {
        throw StateError('listener only');
      });
    },
    (e, s) {
      if (!zoneError.isCompleted) zoneError.complete();
    },
  );
  await stable.done;
  await zoneError.future;
  // close while async handler is suspended expires its output immediately.
  gate = Completer<void>();
  final held = await connection.openStream('hold', args);
  final sub = held.messages.listen((_) {}, onError: (Object _) {});
  await Future<void>.delayed(Duration.zero);
  held.close();
  await streamFailure(31, () => held.done);
  await Future<void>.delayed(Duration.zero);
  await streamFailure(40, () => escaped!.send(args));
  gate.complete();
  gate = null;
  await sub.cancel();
  if (platform != null) {
    final native = await caller.lookup(
      platform == 'remote' ? 'remote.stream' : 'platform.stream',
    );
    final s = await native.openStream('normal', args);
    final maps = await s.messages.toList();
    await s.done;
    checkStream(
      maps.length == 3 && maps.every((m) => m.getInt64('n') == 42),
      'native producer',
    );
    final failureStream = await native.openStream('throw', args);
    final failureMessage = streamFailure(
      9004,
      () => failureStream.messages.drain<void>(),
    );
    await streamFailure(9004, () => failureStream.done);
    await failureMessage;
    final large = server.buildMap((b) {
      b.putInt64('n', 42);
      b.putString('payload', 'x' * 100000);
    });
    final largeStream = await native.openStream('normal', large);
    final retained = await largeStream.messages.toList();
    await largeStream.done;
    checkStream(
      retained.length == 3 &&
          retained.every(
            (m) => m.getString('payload').toString().length == 100000,
          ),
      'shared stream payload',
    );
    final reverse = await native.openStream('reverse', args);
    final summary = await reverse.messages.toList();
    await reverse.done;
    checkStream(summary.single.getInt64('count') == 3, 'native consumer');
  }
  await registration.unregister();
  await server.close();
  await caller.close();
}
