// ignore_for_file: avoid_print
import 'dart:io';
import 'dart:isolate';
import 'package:flex_bootstrap/flex.dart';
import 'package:flex_bootstrap/flex_bootstrap.dart';

void ensure(bool value) {
  if (!value) throw StateError('resource policy assertion');
}

void failure(int code, void Function() action) {
  try {
    action();
  } on FlexFailure catch (e) {
    ensure(e.code == code);
    return;
  }
  throw StateError('expected resource rejection $code');
}

Future<void> main(List<String> args) async {
  final path = File(args.single).absolute.path;
  final binding = BootstrapBinding(libraryPath: path),
      flex = Flex(libraryPath: path);
  final before = flex.buildMap((b) => b.putString('key', 'stable'));
  final identity = {
    'realm': 'dart.resources',
    'role': 'host',
    'backend': 'local',
    'credential': List.filled(32, 76),
    'debug': {'enabled': true},
  };
  var host = await binding.command(
    1,
    input: {
      ...identity,
      'resources': {
        'data': {
          'max_bytes': 1024,
          'max_elements': 2,
          'max_depth': 2,
          'metadata_bytes': 4096,
          'max_work': 4096,
        },
        'diagnostics': {'default_rows': 1, 'page_rows': 2},
      },
    },
  );
  ensure(before.getString('key').toString() == 'stable');
  failure(13, () => flex.buildMap((_) {}, initialCapacity: 1025));
  failure(13, () => flex.buildList((_) {}, initialCapacity: 1025));
  failure(13, () => flex.buildMap((b) => b.putString('s', 'x' * 1024)));
  failure(
    13,
    () => flex.buildList((b) {
      b.addNull();
      b.addNull();
      b.addNull();
    }),
  );
  failure(13, () => flex.buildList((b) => b.addList((b) => b.addList((b) {}))));
  ensure(flex.buildMap((b) => b.putInt64('n', 42)).getInt64('n') == 42);
  final page = await flex.debug.snapshot();
  ensure(page.sources.single.resources.length == 1);
  // A separately initialized worker isolate reads the same native policy.
  ensure(await verifyWorker(path));
  await flex.close();
  await binding.command(7, handle: host.handle);
  host = await binding.command(
    1,
    input: {
      ...identity,
      'resources': {
        'data': {
          'max_bytes': 32 << 20,
          'max_depth': 256,
          'max_work': 128 << 20,
        },
        'call': {
          'method_bytes': 512,
          'error_message_bytes': 7,
          'error_stack_bytes': 9,
        },
        'bootstrap': {'input_bytes': 65536, 'result_bytes': 131072},
        'registry': {'name_bytes': 20000},
      },
    },
  );
  final current = Flex(libraryPath: path);
  void fill(FlexListBuilder b, int n) {
    if (n == 0) {
      b.addInt64(42);
    } else {
      b.addList((b) => fill(b, n - 1));
    }
  }

  final deep = current.buildList((b) => fill(b, 100));
  ensure(current.readList(deep.toBytes()).length == 1);
  final large = current.buildMap(
    (b) => b.putBytes('b', List.filled((16 << 20) + 1, 7)),
  );
  ensure(large.getBytes('b').length == (16 << 20) + 1);
  final server = Flex(libraryPath: path),
      client = Flex(libraryPath: path),
      method = 'm' * 512;
  await server.registerCall('resource.echo', (call) {
    ensure(call.method == method);
    return call.args;
  });
  final connection = await client.lookup('resource.echo');
  ensure(
    (await connection.call(method, before)).getString('key').toString() ==
        'stable',
  );
  await server.registerCall(
    'resource.error',
    (_) => throw const FlexRpcFailure(
      9001,
      message: '😀😀😀',
      remoteStackTrace: '中文😀abc',
    ),
  );
  final errors = await client.lookup('resource.error');
  try {
    await errors.call('throw', before);
    throw StateError('Expected configured error');
  } on FlexRpcFailure catch (error) {
    ensure(
      error.code == 9001 &&
          error.message == '😀' &&
          error.remoteStackTrace == '中文',
    );
  }
  final context = await binding.openContext('large.bootstrap');
  final endpoint = await context.register('n' * 18000);
  ensure((endpoint as Map)['name'] == 'n' * 18000);
  await context.close();
  await server.close();
  await client.close();
  await current.close();
  await binding.command(7, handle: host.handle);
  print('DART_RESOURCES_PASS');
}

// A separate lexical scope prevents capture of finalizable Flex owners.
Future<bool> verifyWorker(String path) => Isolate.run(() {
  final other = Flex(libraryPath: path);
  try {
    other.buildMap((b) => b.putString('s', 'x' * 1024));
    return false;
  } on FlexFailure catch (e) {
    return e.code == 13;
  }
});
