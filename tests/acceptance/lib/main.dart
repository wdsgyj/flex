// ignore_for_file: avoid_print
import 'dart:async';
import 'dart:io';
import 'dart:convert';
import 'dart:isolate';

import 'package:flutter/material.dart' hide Flex;
import 'package:flutter/services.dart';
import 'package:flex_bootstrap/flex.dart';
import 'data_tests/data_smoke.dart' show dataSmoke;
import 'data_tests/data_contract.dart';
import 'data_tests/builder_contract.dart';
import 'data_tests/stream_contract.dart' show streamContract;
import 'data_tests/rpc_contract.dart' show rpcContract;
import 'data_tests/debug_contract.dart' show debugContract;
import 'data_tests/remote_contract.dart' show remoteContract;
import 'data_tests/data_benchmark.dart' show registerDataBenchmark;
import 'rpc_benchmark.dart' show runRpcBenchmark;
import 'isolate_benchmark.dart' show runIsolateBenchmark;
import 'validation_benchmark.dart' show runValidationBenchmark;
import 'dm_e2e.dart' show dmE2e;
import 'package:flex_bootstrap/flex_bootstrap.dart';

// Only the independent-VM test host receives a concrete image path.
String dmCorePath() => Platform.isAndroid
    ? 'libflex_runtime.so'
    : '${File(Platform.resolvedExecutable).parent.path}/../Frameworks/FlexRuntime.framework/FlexRuntime';

Future<T> eventually<T>(Future<T> Function() action) async {
  Object? error;
  for (var i = 0; i < 200; i++) {
    try {
      return await action();
    } catch (e) {
      error = e;
      await Future<void>.delayed(const Duration(milliseconds: 100));
    }
  }
  throw StateError('Deadline: $error');
}

void main() {
  WidgetsFlutterBinding.ensureInitialized();
  runApp(
    const MaterialApp(
      home: Scaffold(body: Center(child: Text('Flex bootstrap acceptance'))),
    ),
  );
  if (const bool.fromEnvironment('flex.dmE2E')) {
    unawaited(() async {
      try {
        await dmE2e(dmCorePath()).timeout(const Duration(seconds: 90));
      } catch (error, stack) {
        print('FLEX_DM_E2E_FAIL $error $stack');
      }
    }());
  } else if (const bool.fromEnvironment('flex.validationBenchmark')) {
    unawaited(runValidationBenchmark());
  } else if (const bool.fromEnvironment('flex.isolateBenchmark')) {
    unawaited(runIsolateBenchmark());
  } else if (const bool.fromEnvironment('flex.rpcBenchmark')) {
    unawaited(runRpcBenchmark(null));
  } else if (const bool.fromEnvironment('flex.benchmark')) {
    registerDataBenchmark(null);
  } else {
    unawaited(smoke());
  }
}

// Test-host barrier: querying status never initializes Core. The host explicitly
// selects Debug/resources before either test Engine starts communication.
Future<BootstrapBinding> acceptanceHost() async {
  final binding = BootstrapBinding();
  await eventually(() async {
    final state = (await binding.command(8)).data as Map;
    if (state['phase'] != 'Ready') throw StateError('Host not ready');
    return true;
  });
  return binding;
}

Future<void> smoke() async {
  try {
    final flex = Flex();
    dataSmoke(flex);
    const assets = 'assets/data/';
    queryContract(flex, await rootBundle.loadString('${assets}queries.json'));
    final manifest = await rootBundle.loadString('${assets}wire/cases.json');
    final files = <String, Uint8List>{};
    for (final c in (jsonDecode(manifest) as Map)['cases'] as List) {
      files[c['file'] as String] = (await rootBundle.load(
        '${assets}wire/${c['file']}',
      )).buffer.asUint8List();
    }
    wireContract(flex, manifest, (name) => files[name]!);
    builderContract(
      flex,
      await rootBundle.loadString('${assets}builders.json'),
    );
    print('FLEX_DART_DATA_PASS');
    final binding = await acceptanceHost();
    final context = await eventually(
      () => binding.openContext('acceptance.dart.primary'),
    );
    await eventually(() => context.lookup('platform.native'));
    await context.register('dart.primary');

    await verifyWorker(null, binding.instance);
    await eventually(() async {
      final data = (await binding.command(8)).data as Map;
      final contexts = data['contexts'] as List;
      if (contexts
              .where(
                (e) => (e as Map)['label'].toString().startsWith(
                  'flutter.engine.',
                ),
              )
              .length <
          2) {
        throw StateError('second Engine missing');
      }
      return true;
    });
    print('FLEX_MULTI_ENGINE_PASS');
    await rpcContract(null, native: true);
    print('FLEX_DART_RPC_PASS');
    await streamContract(null, platform: Platform.operatingSystem);
    print('FLEX_STREAM_PASS');
    await Future<void>.delayed(const Duration(milliseconds: 300));
    await eventually(() async {
      final data = (await binding.command(8)).data as Map;
      final contexts = data['contexts'] as List;
      if (contexts
              .where(
                (e) => (e as Map)['label'].toString().startsWith(
                  'flutter.engine.',
                ),
              )
              .length !=
          1) {
        throw StateError('Engine context not detached');
      }
      return true;
    });
    await context.lookup('platform.native');
    await context.close();
    await debugContract(null);
    if (!Platform.isIOS) {
      await eventually(() => flex.lookup('remote.stream'));
      await streamContract(null, platform: 'remote');
      await remoteContract(null);
    }
    final snapshot = (await binding.command(8)).data;
    print('FLEX_ACCEPTANCE_PASS ${Platform.operatingSystem} $snapshot');
  } catch (e, st) {
    print('FLEX_ACCEPTANCE_FAIL $e $st');
  }
}

@pragma('vm:entry-point')
void secondary() {
  WidgetsFlutterBinding.ensureInitialized();
  unawaited(_secondaryRpc());
}

Future<void> _secondaryRpc() async {
  try {
    await acceptanceHost();
    final flex = Flex();
    await eventually(
      () => flex.registerCall('dart.secondary.rpc', (call) {
        if (call.method == 'hold') return Completer<FlexMap>().future;
        return flex.buildMap((b) => b.putString('engine', 'secondary'));
      }),
    );
  } catch (e) {
    print('FLEX_ACCEPTANCE_FAIL secondary RPC $e');
  }
}

@pragma('vm:entry-point')
void ffiFirst(List<String> args) async {
  final binding = BootstrapBinding();
  final context = await binding.openContext('loader.dart');
  await context.register('loader.dart');
  final flex = Flex();
  await flex.registerCall('loader.echo', (call) => call.args);
  final marker = File(args.single);
  final pending = File('${marker.path}.pending');
  await pending.writeAsString(jsonEncode({'instance': binding.instance}));
  await pending.rename(marker.path);
  final start = File('${marker.path}.upgrade');
  while (!await start.exists()) {
    await Future<void>.delayed(const Duration(milliseconds: 5));
  }
  await flex.runtime.enableCrossProcess(
    CrossProcessOptions.server(realm: 'loader.acceptance'),
  );
  await context.lookup('loader.kotlin');
  await File('${marker.path}.done').writeAsString('ok');
  ReceivePort().listen((_) {});
}

Future<void> verifyWorker(String? path, List<int> instance) =>
    Isolate.run(() async {
      final worker = BootstrapBinding(
        libraryPath: path,
        expectedInstance: instance,
      );
      final c = await worker.openContext('acceptance.dart.worker');
      await c.lookup('platform.native');
      await c.lookup('dart.primary');
      await c.close();
    });
