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
  final stop = Completer<void>();
  final flutter = await flex.lookup('flutter.e2e');
  await flex.register('dm.e2e', (call) async {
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
  final args = flex.buildMap((b) => b.putString('origin', 'dm'));
  final echoed = await flutter.call('async', args);
  if (echoed.getString('origin').toString() != 'dm') {
    throw StateError('Flutter response changed DM arguments');
  }
  await flutter.call('dmReady', args);
  await stop.future;
  await flex.close();
  return 'done';
}
