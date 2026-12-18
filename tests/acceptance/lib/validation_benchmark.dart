// ignore_for_file: avoid_print
import 'dart:convert';
import 'dart:io';
import 'package:flutter/services.dart';
import 'rpc_benchmark.dart';
import 'rpc_fixtures.dart';

const _method = MethodChannel('flex.bench.method');

// One APK; immutable process policy selected by the native host on each start.
Future<void> runValidationBenchmark() async {
  final b = RpcBenchmark(null, localOnly: false);
  try {
    await b.initialize();
    final trial = (await _method.invokeMethod<int>('trial'))!;
    final resources = (await b.diagnostics.command(14)).data as Map;
    final validate = (resources['data'] as Map)['validate_data'] as bool;
    final remoteValidate = (await b.reverse.call(
      'validationPolicy',
      b.prepared['small']!,
    )).getBool('validate_data');
    if (remoteValidate != validate) {
      throw StateError('Remote validation policy mismatch');
    }
    print('FLEX_RPC_BENCHMARK_READY');
    final capacity = await b.capacitySamples(trial);
    final cases = [
      for (final payload in ['small', 'map512', 'map4096', 'blob1024k'])
        for (final mode in [
          'method',
          'default-growth',
          'preallocated',
          'reuse',
          'socket-default-growth',
          'socket-preallocated',
          'socket-reuse',
        ])
          for (final full in [false, true]) (payload, mode, full),
    ];
    final offset = trial * 7 % cases.length;
    final results = <Map<String, Object?>>[];
    for (final (payload, mode, full) in [
      ...cases.skip(offset),
      ...cases.take(offset),
    ]) {
      await b.boundary();
      final size = b.prepared[payload]!.toBytes().length;
      final initial = mode.endsWith('preallocated') && size > 256 ? size : 256;
      final isMethod = mode == 'method';
      final route = isMethod
          ? 'method'
          : (mode.startsWith('socket-') ? 'socket' : 'ffi');
      final connection = route == 'socket' ? b.remote : b.local;
      final check = b.build(b.payloads[payload]!, initialCapacity: initial);
      final echo = isMethod
          ? await _method.invokeMethod<Object>('echo', b.payloads[payload])
          : materialize(await connection.call('echo', check));
      if (base64Encode(check.toBytes()) !=
              base64Encode(b.prepared[payload]!.toBytes()) ||
          payloadChecksum(echo) != b.expected[payload]) {
        throw StateError('Validation comparison echo/wire mismatch');
      }
      final row = await b.sample(
        route,
        payload,
        !mode.endsWith('reuse'),
        size < 1024 ? 600 : (size < 65536 ? 150 : 60),
        1,
        full: full,
        initialCapacity: initial,
      );
      row.addAll({
        'capacity_mode': mode,
        'checksum': true,
        'initial_capacity_bytes': !isMethod && !mode.endsWith('reuse')
            ? initial
            : null,
      });
      print(
        'FLEX_RPC_BENCHMARK_PROGRESS validation ${results.length + 1}/${cases.length}',
      );
      results.add(row);
    }
    final report = {
      'runtime': Platform.version,
      'platform': Platform.operatingSystem,
      'validate_data': validate,
      'remote_validate_data': remoteValidate,
      'topology': b.topology,
      'results': results,
      'capacity_results': capacity,
      'checksum': true,
    };
    await _method.invokeMethod<void>('report', jsonEncode(report));
    print('FLEX_RPC_BENCHMARK_FILE');
  } catch (error, stack) {
    print('FLEX_BENCHMARK_FAIL validation $error $stack');
  } finally {
    await b.flex.close();
  }
}
