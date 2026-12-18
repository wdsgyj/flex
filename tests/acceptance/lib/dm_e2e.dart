import 'dart:async';
import 'dart:ffi';
import 'dart:io';
import 'dart:typed_data';
import 'package:ffi/ffi.dart';
import 'package:flex_bootstrap/flex.dart';
import 'package:flex_bootstrap/flex_bootstrap.dart';

void check(bool condition, String message) {
  if (!condition) throw StateError(message);
}

Future<void> expectFailure(int code, FutureOr<FlexMap> Function() call) async {
  try {
    await call();
  } on FlexRpcFailure catch (error) {
    check(error.code == code, 'Expected $code, received ${error.code}');
    return;
  }
  throw StateError('Expected RPC failure $code');
}

Future<void> dmE2e(String corePath) async {
  final directory = File(Platform.resolvedExecutable).parent.parent;
  final library = DynamicLibrary.open(
    Platform.isAndroid
        ? 'libflex_dm_test.so'
        : '${directory.path}/Frameworks/libflex_dm_test.dylib',
  );
  final start = library
      .lookupFunction<
        Int32 Function(Pointer<Utf8>),
        int Function(Pointer<Utf8>)
      >('flex_dm_test_start');
  final status = library.lookupFunction<Int32 Function(), int Function()>(
    'flex_dm_test_status',
  );
  final error = library
      .lookupFunction<Pointer<Utf8> Function(), Pointer<Utf8> Function()>(
        'flex_dm_test_error',
      );
  void healthy() {
    if (status() == -1) throw StateError(error().toDartString());
  }

  final binding = BootstrapBinding();
  final host = await binding.command(
    Platform.isAndroid ? 8 : 1,
    input: {
      'realm': 'dm.flutter.e2e',
      'role': 'host',
      'backend': 'local',
      'credential': List.generate(32, (i) => i + 1),
    },
  );
  final flex = Flex();
  final ready = Completer<void>();
  var reverseCalls = 0;
  await flex.registerStream('flutter.stream', (call, output) async {
    for (var i = 0; i < 3; i++) {
      await output.send(call.args);
    }
  });
  await flex.registerCall('flutter.e2e', (call) async {
    switch (call.method) {
      case 'echo':
        reverseCalls++;
        return call.args;
      case 'async':
        await Future<void>.delayed(const Duration(milliseconds: 5));
        check(
          call.args.getString('origin').toString() == 'dm',
          'DM initiated payload',
        );
        return call.args;
      case 'dmReady':
        if (Platform.isAndroid) {
          check(call.args.getBool('jniChecked'), 'DM JNI validation missing');
          // ignore: avoid_print
          print('FLEX_DM_JNI_PASS');
        }
        ready.complete();
        return call.args;
      default:
        throw FlexRpcFailure.unknownMethod;
    }
  });
  final path = corePath.toNativeUtf8();
  try {
    check(start(path) == 0, 'DM native start');
  } finally {
    calloc.free(path);
  }
  for (var i = 0; !ready.isCompleted && i < 600; i++) {
    healthy();
    await Future<void>.delayed(const Duration(milliseconds: 20));
  }
  check(ready.isCompleted, 'DM ready timed out');
  final dm = await flex.lookup('dm.e2e');
  final empty = flex.buildMap((_) {});
  final identity = await dm.call('identity', empty);
  check(identity.getString('side').toString() == 'dm', 'Wrong Dart peer');
  check(identity.getInt64('pid') == pid, 'DM must run in Flutter process');
  check(
    identity.getInt64('post') != NativeApi.postCObject.address,
    'VM notification entries must differ',
  );
  final id = identity.getBytes('core');
  for (var i = 0; i < 16; i++) {
    check(id.get(i) == binding.instance[i], 'DM loaded a different Rust Core');
  }
  // ignore: avoid_print
  print(
    'FLEX_DM_IDENTITY_PASS dm=${identity.getString('version')} flutter=${Platform.version}',
  );
  final args = flex.buildMap((b) {
    b.putString('text', 'DM↔Flutter 中文🙂');
    b.putMap('child', (m) => m.putInt64('n', 42));
    b.putBytes(
      'blob',
      Uint8List.fromList(List.generate(256 << 10, (i) => i & 255)),
    );
  });
  final dmStream = await flex.lookup('dm.stream');
  final stream = await dmStream.openStream('normal', args);
  final streamMaps = await stream.messages.toList();
  await stream.done;
  check(
    streamMaps.length == 3 &&
        streamMaps.every((map) => map.getBytes('blob').length == 256 << 10),
    'DM to Flutter stream payload',
  );
  final failed = await dmStream.openStream('throw', empty);
  try {
    await failed.messages.drain<void>();
    throw StateError('Expected DM stream error');
  } on FlexRpcFailure catch (error) {
    check(
      error.code == 9007 && error.remoteStackTrace == 'dm-stream:42',
      'DM stream error details',
    );
  }
  // ignore: avoid_print
  print('FLEX_DM_STREAM_PASS');
  FlexMap? retained;
  for (final method in ['echo', 'async', 'reverse']) {
    final pending = dm.call(method, args);
    check(pending is Future<FlexMap>, 'Dart peer must complete asynchronously');
    final result = await pending;
    check(
      result.getString('text').toString() == 'DM↔Flutter 中文🙂',
      'Text changed',
    );
    final blob = result.getBytes('blob');
    check(blob.length == 256 << 10, 'Blob length changed');
    for (var i = 0; i < blob.length; i++) {
      check(blob.get(i) == (i & 255), 'Blob contents changed');
    }
    retained = result.getMap('child');
  }
  check(reverseCalls == 1, 'DM→Flutter nested call missing');
  await Future.wait(
    List.generate(32, (_) async {
      final result = await dm.call('echo', empty);
      check(result.length == 0, 'Concurrent response changed');
    }),
  );
  await expectFailure(35, () => dm.call('missing', empty));
  await expectFailure(
    32,
    () => dm.call('hold', empty, timeout: const Duration(milliseconds: 10)),
  );
  final cancel = FlexCancellation();
  final pending = dm.call('hold', empty, cancellation: cancel);
  final canceled = expectFailure(31, () => pending);
  cancel.cancel();
  await canceled;
  final closing = expectFailure(34, () => dm.call('hold', empty));
  await dm.call('stop', empty);
  await closing;
  for (var i = 0; status() == 1 && i < 600; i++) {
    await Future<void>.delayed(const Duration(milliseconds: 20));
  }
  healthy();
  check(status() == 2, 'DM VM did not finish cleanup');
  await expectFailure(33, () => dm.call('echo', empty));
  check(retained!.getInt64('n') == 42, 'DM shutdown broke retained data');
  final self = await flex.lookup('flutter.e2e');
  check(
    (await self.call('echo', empty)).length == 0,
    'DM shutdown broke Flutter',
  );
  await flex.close();
  final snapshot = (await binding.command(8)).data as Map;
  check((snapshot['rpc'] as Map)['requests'] == 0, 'RPC request leak');
  check((snapshot['rpc'] as Map)['connections'] == 0, 'RPC connection leak');
  if (Platform.isAndroid) {
    await FlexRuntime().shutdown();
  } else {
    await binding.command(7, handle: host.handle);
  }
  // ignore: avoid_print
  print('FLEX_DM_E2E_PASS');
}
