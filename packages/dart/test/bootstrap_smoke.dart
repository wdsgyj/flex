// ignore_for_file: avoid_print
import 'dart:isolate';
import 'dart:io';
import 'package:flex_bootstrap/flex_bootstrap.dart';

Future<void> main(List<String> args) async {
  final path = File(args.single).absolute.path;
  final a = BootstrapBinding(libraryPath: path),
      b = BootstrapBinding(
        libraryPath: path,
        expectedInstance: BootstrapBinding(libraryPath: path).instance,
      );
  try {
    BootstrapBinding(libraryPath: path, expectedInstance: List.filled(16, 0));
    throw StateError('accepted wrong Core');
  } on BootstrapFailure catch (e) {
    if (e.code != 19) rethrow;
  }
  final config = {
    'realm': 'dart.test',
    'role': 'host',
    'backend': 'local',
    'credential': List.filled(32, 72),
  };
  final host = await a.command(1, input: config);
  final c = await a.openContext('isolate-a'),
      d = await b.openContext('isolate-b');
  await c.register('dart.service');
  await d.lookup('dart.service');
  await verifyWorker(path, a.instance);
  final ready = ReceivePort();
  final doomed = await Isolate.spawn(doomedWorker, (
    path,
    a.instance,
    ready.sendPort,
  ));
  await ready.first;
  await d.lookup('doomed.service');
  doomed.kill(priority: Isolate.immediate);
  var removed = false;
  for (var i = 0; i < 200; i++) {
    try {
      await d.lookup('doomed.service');
    } on BootstrapFailure catch (e) {
      if (e.code != 11) rethrow;
      removed = true;
      break;
    }
    await Future<void>.delayed(const Duration(milliseconds: 10));
  }
  if (!removed) throw StateError('killed isolate retained registration');
  await c.close();
  try {
    await d.lookup('dart.service');
    throw StateError('context service still present');
  } on BootstrapFailure catch (e) {
    if (e.code != 11) rethrow;
  }
  await d.register('survivor');
  await d.close();
  await a.command(7, handle: host.handle);
  print('DART_BOOTSTRAP_PASS');
}

Future<void> verifyWorker(String path, List<int> instance) =>
    Isolate.run(() async {
      final bridge = BootstrapBinding(
        libraryPath: path,
        expectedInstance: instance,
      );
      final c = await bridge.openContext('worker');
      await c.lookup('dart.service');
      await c.close();
    });

void doomedWorker((String, List<int>, SendPort) args) async {
  final bridge = BootstrapBinding(
    libraryPath: args.$1,
    expectedInstance: args.$2,
  );
  final owned = await bridge.openContext('doomed-isolate');
  await owned.register('doomed.service');
  args.$3.send(true);
  ReceivePort().listen((_) {});
}
