// ignore_for_file: avoid_print
import 'dart:async';
import 'dart:typed_data';
import 'package:flex_bootstrap/flex_bootstrap.dart';
import 'package:flex_bootstrap/flex.dart';
import 'rpc_contract.dart' show rpcFailureDetails;

void requireRemote(bool value, String message) {
  if (!value) throw StateError(message);
}

Future<T> remoteEventually<T>(Future<T> Function() action) async {
  Object? last;
  for (var i = 0; i < 200; i++) {
    try {
      return await action();
    } catch (error) {
      last = error;
    }
    await Future<void>.delayed(const Duration(milliseconds: 50));
  }
  throw StateError('Remote acceptance deadline: $last');
}

Future<void> remoteError(int code, FutureOr<FlexMap> Function() action) async {
  try {
    await action();
  } on FlexRpcFailure catch (error) {
    requireRemote(error.code == code, 'Expected $code, got ${error.code}');
    return;
  }
  throw StateError('Expected RPC error $code');
}

/// Shared by release Flutter hosts and standalone Dart JIT/AOT with Swift helper.
Future<void> remoteContract(String? path) async {
  var phase = 'setup';
  try {
    final flex = Flex(libraryPath: path);
    await flex.registerCall('dart.remote', (call) {
      switch (call.method) {
        case 'echo':
          return call.args;
        case 'async':
          return Future<FlexMap>.delayed(
            const Duration(milliseconds: 100),
            () => call.args,
          );
        case 'throw':
          Error.throwWithStackTrace(
            StateError('remote Dart failure'),
            StackTrace.fromString('remote-dart-origin:42'),
          );
        default:
          throw FlexRpcFailure.unknownMethod;
      }
    });
    final control = await flex.lookup('platform.async');
    final args = flex.buildMap((b) {
      b.putInt64('n', 42);
      b.putMap('child', (m) => m.putString('s', 'retained'));
      b.putString('unicode', '中文🦀');
    });
    var original = await remoteEventually(() => flex.lookup('remote.rpc'));
    var keep = await remoteEventually(() => flex.lookup('remote.keep'));
    await keep.call('prepare', args);
    final result = original.call('echo', args);
    requireRemote(
      result is Future<FlexMap>,
      'A remote invocation completed inline',
    );
    final retained = (await result).getMap('child');
    for (final method in ['echo', 'async', 'roundtrip', 'verify']) {
      final value = await keep.call(
        method,
        args,
        timeout: const Duration(seconds: 5),
      );
      requireRemote(
        value.getInt64('n') == 42 &&
            value.getString('unicode').toString() == '中文🦀',
        'Remote $method',
      );
    }
    phase = 'peer debug';
    final reports = await flex.debug.snapshot(includePeers: true, limit: 4);
    requireRemote(
      reports.complete && reports.sources.length == 2,
      'Peer Debug collection',
    );
    final own = await flex.debug.snapshot(limit: 1);
    final peerSource = reports.sources
        .firstWhere((s) => s.source != own.sources.single.source)
        .source;
    final peer = await flex.debug.inspect('process:0', source: peerSource);
    requireRemote(peer?.kind == 'process', 'Peer Debug inspect');
    final absent = await flex.debug.snapshot(
      source: '00000000000000000000000000000000',
    );
    requireRemote(
      !absent.complete && absent.missingSources.single.code == 37,
      'Debug missing source',
    );
    phase = 'shared storage';
    final large = flex.buildMap((b) {
      b.putInt64('n', 42);
      b.putMap('child', (m) {
        m.putBytes(
          'data',
          Uint8List.fromList(List.generate(256 << 10, (i) => i & 255)),
        );
        m.putString('s', 'shared retained');
      });
    });
    final sharedChild = (await keep.call('roundtrip', large)).getMap('child');
    for (var i = 0; i < 8; i++) {
      final value = await keep.call('echo', large);
      requireRemote(
        value.getMap('child').getBytes('data').get(131071) == 255,
        'Shared echo bytes',
      );
    }
    final debug =
        (await BootstrapBinding(libraryPath: path).command(8)).data as Map;
    final links = ((debug['rpc'] as Map)['network'] as Map)['owners'] as List;
    requireRemote(
      links.any((v) {
        final storage = (v as Map)['storage'] as Map;
        return storage['shared'] == true &&
            (storage['offered'] as int) > 0 &&
            (storage['imported'] as int) > 0;
      }),
      'Shared transport was not exercised',
    );
    await remoteError(35, () => original.call('unknown', args));
    await rpcFailureDetails(36, () => original.call('throw', args));
    final custom = await rpcFailureDetails(
      9001,
      () => original.call('customError', args),
      reason: 'remote business reason',
    );
    requireRemote(
      custom.remoteStackTrace.contains('origin-remote:42'),
      'Remote custom stack lost',
    );
    await rpcFailureDetails(36, () => keep.call('throwAsync', args));
    final forwarded = await rpcFailureDetails(
      36,
      () => keep.call('forwardError', args),
      reason: 'remote Dart failure',
    );
    requireRemote(
      forwarded.remoteStackTrace == 'remote-dart-origin:42',
      'Remote forwarding replaced Dart origin',
    );
    await remoteError(
      32,
      () => keep.call('async', args, timeout: const Duration(milliseconds: 1)),
    );
    for (var i = 0; i < 30; i++) {
      final cancel = FlexCancellation();
      final pending = remoteError(
        31,
        () => keep.call('async', args, cancellation: cancel),
      );
      cancel.cancel();
      await pending;
    }
    phase = 'backpressure';
    var accepted = 0, pressured = 0, unavailable = 0;
    await Future.wait(
      List.generate(100, (_) async {
        try {
          requireRemote(
            (await keep.call('echo', args)).getInt64('n') == 42,
            'Concurrent remote request',
          );
          accepted++;
        } on FlexRpcFailure catch (error) {
          // A burst exceeding the bounded queue can be rejected before submission.
          // The caller chooses its policy; the runtime must not retry it silently.
          if (error.code == 13) {
            pressured++;
          } else if (error.code == 37 || error.code == 38) {
            // The bounded dispatch queue may retire the link. Record its
            // terminal outcome and never replay a possibly executed request.
            unavailable++;
          } else {
            rethrow;
          }
        }
      }),
    );
    requireRemote(
      accepted + pressured + unavailable == 100,
      'Burst did not settle every request',
    );
    if (unavailable > 0) {
      await remoteError(37, () => keep.call('echo', args));
      keep = await flex.lookup('remote.keep');
      original = await flex.lookup('remote.rpc');
      await keep.call('prepare', args);
    }
    requireRemote(
      (await keep.call('echo', args)).getInt64('n') == 42,
      'Explicit lookup after pressure did not recover',
    );
    phase = 'withdraw/replace';
    await keep.call('withdraw', args);
    await remoteError(33, () => original.call('echo', args));
    await keep.call('replace', args);
    await remoteError(33, () => original.call('echo', args));
    final replacement = await flex.lookup('remote.rpc');
    requireRemote(
      (await replacement.call('echo', args)).getInt64('n') == 42,
      'Explicit replacement lookup',
    );
    // Execution began, then the peer disappeared before replying: no retry.
    phase = 'peer exit';
    await remoteError(38, () => keep.call('die', args));
    final missingPeer = await flex.debug.snapshot(source: peerSource);
    requireRemote(
      !missingPeer.complete && missingPeer.missingSources.single.code == 37,
      'Dead Debug source',
    );
    await remoteError(37, () => keep.call('echo', args));
    final stale = keep;
    phase = 'explicit restart';
    await control.call('restartRemote', args);
    keep = await remoteEventually(() => flex.lookup('remote.keep'));
    await remoteError(37, () => stale.call('echo', args));
    await keep.call('prepare', args);
    phase = 'broker stop';
    await control.call('stopBroker', args);
    await remoteError(6, () async {
      await flex.lookup('remote.keep');
      return args;
    });
    for (final method in ['echo', 'roundtrip']) {
      requireRemote(
        (await keep.call(method, args)).getInt64('n') == 42,
        'Broker-independent $method',
      );
    }
    await remoteError(38, () => keep.call('die', args));
    await flex.close();
    requireRemote(
      retained.getString('s').toString() == 'retained',
      'Subview invalidated by process/context death',
    );
    final saved = sharedChild.getBytes('data');
    requireRemote(
      saved.length == 256 << 10 &&
          saved.get(0) == 0 &&
          saved.get(262143) == 255 &&
          sharedChild.getString('s').toString() == 'shared retained',
      'Shared subview changed after peer death/restart',
    );
    await Future<void>.delayed(const Duration(milliseconds: 150));
    print('FLEX_REMOTE_RPC_PASS');
  } catch (error) {
    throw StateError('Remote $phase: $error');
  }
}
