import 'dart:async';
import 'dart:ffi';
import 'dart:io';

import 'package:flex_bootstrap/flex.dart';
import 'package:flex_bootstrap/flex_bootstrap.dart';

// Compiled by DM, with its own AOT program and VM. Flutter never invokes this
// function directly; the test-only native DM host starts its session.
Future<String> runPeer(String path) async {
  final flex = Flex(libraryPath: path);
  final binding = BootstrapBinding(libraryPath: path);
  if (Platform.isAndroid) await checkAndroidJni(flex);
  final stop = Completer<void>();
  final flutter = await flex.lookup('flutter.e2e');
  await flex.registerStream('dm.stream', (call, output) async {
    if (call.method == 'throw') {
      throw const FlexRpcFailure(
        9007,
        message: 'DM stream failure',
        remoteStackTrace: 'dm-stream:42',
      );
    }
    for (var i = 0; i < 3; i++) {
      await output.send(call.args);
    }
  });
  await flex.registerCall('dm.e2e', (call) async {
    switch (call.method) {
      case 'identity':
        return flex.buildMap((b) {
          b.putString('side', 'dm');
          b.putString('version', Platform.version);
          b.putInt64('pid', pid);
          b.putInt64('post', NativeApi.postCObject.address);
          b.putBytes('core', binding.instance);
        });
      case 'echo':
        return call.args;
      case 'async':
        await Future<void>.delayed(const Duration(milliseconds: 10));
        return call.args;
      case 'reverse':
        return await flutter.call('echo', call.args);
      case 'hold':
        return Completer<FlexMap>().future;
      case 'stop':
        // Let the response complete before ending this adapter.
        Timer(const Duration(milliseconds: 100), () => stop.complete());
        return call.args;
      default:
        throw FlexRpcFailure.unknownMethod;
    }
  });
  final args = flex.buildMap((b) {
    b.putString('origin', 'dm');
    b.putBool('jniChecked', Platform.isAndroid);
  });
  final echoed = await flutter.call('async', args);
  if (echoed.getString('origin').toString() != 'dm') {
    throw StateError('Flutter response changed DM arguments');
  }
  final stream = await (await flex.lookup(
    'flutter.stream',
  )).openStream('normal', args);
  final messages = await stream.messages.toList();
  await stream.done;
  if (messages.length != 3 ||
      messages.any((map) => map.getString('origin').toString() != 'dm')) {
    throw StateError('Flutter to DM stream changed data');
  }
  await flutter.call('dmReady', args);
  await stop.future;
  await flex.close();
  return 'done';
}

// Runs on DM's pinned native root thread, already attached by the host.
Future<void> checkAndroidJni(Flex flex) async {
  final connection = await flex.lookup('kotlin.dm');
  final args = flex.buildMap((b) => b.putInt64('n', 42));
  final identity = await connection.call('identity', args);
  if (identity.getString('thread').toString() != 'flex-dm-root') {
    throw StateError('Kotlin handler left the DM root thread');
  }
  final tid = identity.getInt64('tid');
  // Exercise warmed callbacks, error recovery, and return from Dart suspension.
  for (var i = 0; i < 2000; i++) {
    final value = connection.call('echo', args);
    if (value is Future<FlexMap> || value.getInt64('n') != 42) {
      throw StateError('Inline JNI callback became asynchronous');
    }
  }
  try {
    await connection.call('failure', args);
    throw StateError('Expected Kotlin failure');
  } on FlexRpcFailure catch (error) {
    if (error.code != 36 || !error.message.contains('DM Kotlin exception')) {
      rethrow;
    }
  }
  await Future<void>.delayed(const Duration(milliseconds: 5));
  if ((await connection.call('identity', args)).getInt64('tid') != tid) {
    throw StateError('DM root executor changed threads');
  }
}
