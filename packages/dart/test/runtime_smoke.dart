// ignore_for_file: avoid_print
import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:isolate';
import 'package:flex_bootstrap/flex.dart';
import 'package:flex_bootstrap/flex_bootstrap.dart';

void ensure(bool value, String reason) {
  if (!value) throw StateError(reason);
}

Future<void> failure(int code, Future<void> Function() action) async {
  try {
    await action();
  } on BootstrapFailure catch (e) {
    ensure(e.code == code, 'Expected $code, got ${e.code}');
    return;
  }
  throw StateError('Expected failure $code');
}

Future<void> main(List<String> args) async {
  final path = File(args.single).absolute.path;
  final flex = Flex(libraryPath: path),
      runtime = FlexRuntime(libraryPath: path);
  final core = BootstrapBinding(libraryPath: path);
  final identity = core.instance;
  final entered = Completer<void>(), resume = Completer<void>();
  // The first RPC registration lazily creates the local runtime.
  final registration = await flex.registerCall('runtime.echo', (call) async {
    if (call.method == 'hold') {
      entered.complete();
      await resume.future;
    }
    return call.args;
  });
  final connection = await flex.lookup('runtime.echo');
  final value = flex.buildMap((b) => b.putInt64('n', 42));
  ensure(
    ((await core.command(8)).data as Map)['role'] == 'local',
    'Passive mode',
  );
  await failure(2, () => runtime.initialize());
  await failure(1, () async {
    await runtime.exportClientConfiguration();
  });
  final pending = Future<FlexMap>.value(connection.call('hold', value));
  await entered.future;
  final directory = await Directory('/tmp/fdart-$pid').create();
  await Process.run('chmod', ['700', directory.path]);
  try {
    await Future.wait(
      List.generate(8, (_) => workerUpgrade(path, directory.path)),
    );
    ensure(jsonEncode(core.instance) == jsonEncode(identity), 'Core replaced');
    resume.complete();
    ensure((await pending).getInt64('n') == 42, 'Pending call lost');
    ensure(
      (await connection.call('echo', value)).getInt64('n') == 42,
      'Old connection lost',
    );
    final config = await runtime.exportClientConfiguration();
    ensure(!config.toString().contains('credential'), 'Credential logged');
    final decoded = ClientConfiguration.decode(config.encode());
    CrossProcessOptions.client(host: decoded);
    await failure(
      2,
      () =>
          runtime.enableCrossProcess(CrossProcessOptions.client(host: decoded)),
    );
    await failure(
      2,
      () => runtime.enableCrossProcess(
        CrossProcessOptions.server(realm: 'other', directory: directory.path),
      ),
    );
    await runtime.enableCrossProcess(
      CrossProcessOptions.server(directory: '${directory.path}/.'),
    );
    await registration.unregister();
    await flex.close();
    await runtime.shutdown();
    await runtime.shutdown();
    ensure(value.getInt64('n') == 42, 'Shutdown damaged data');
    await failure(15, () async {
      await core.openContext('closed');
    });
    await runtime.initialize(
      resources: {
        'registry': {'endpoints': 2},
      },
    );
    final fresh = Flex(libraryPath: path);
    await fresh.registerCall('fresh', (call) => call.args);
    await fresh.close();
    await runtime.shutdown();
  } finally {
    await directory.delete(recursive: true);
  }
  print('DART_RUNTIME_PASS');
}

Future<void> workerUpgrade(String path, String directory) =>
    Isolate.run(() async {
      await FlexRuntime(
        libraryPath: path,
      ).enableCrossProcess(CrossProcessOptions.server(directory: directory));
    });
