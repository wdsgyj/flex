// ignore_for_file: avoid_print
import 'dart:async';
import 'dart:convert';
import 'dart:ffi';
import 'dart:io';
import 'dart:isolate';

import 'package:flex_bootstrap/flex.dart';
import 'package:flutter/services.dart';
import 'rpc_benchmark.dart';
import 'key_benchmark.dart';
import 'rpc_fixtures.dart';

const _channel = MethodChannel('flex.bench.method');
const _taskQueueChannel = MethodChannel('flex.bench.method.taskqueue');

// Runs all timed operations inside the selected isolate. Only final results
// cross SendPort; isolate startup, discovery and thread probes are untimed.
Future<Map<String, Object?>> measureIsolate(
  int trial,
  RootIsolateToken? token,
) async {
  final label = token == null ? 'root' : 'background';
  if (token != null) BackgroundIsolateBinaryMessenger.ensureInitialized(token);
  final b = RpcBenchmark(null, localOnly: true);
  try {
    await b.initialize();
    final gettid = DynamicLibrary.process()
        .lookupFunction<Int32 Function(), int Function()>('gettid');
    final observations = <Map<String, Object?>>[];
    for (var i = 0; i < 20; i++) {
      final caller = gettid();
      final identity = b.local.call('threadIdentity', b.prepared['small']!);
      if (identity is! FlexMap || identity.getInt64('tid') != caller) {
        throw StateError('Native handler must execute synchronously on caller');
      }
      final method = (await _channel.invokeMapMethod<String, Object?>(
        'threadIdentity',
      ))!;
      if (method['pid'] != pid ||
          identity.getInt64('pid') != pid ||
          method['main'] != true ||
          identity.getBool('main') != (token == null) ||
          (token == null ? caller != method['tid'] : caller == method['tid'])) {
        throw StateError('Unexpected $label threading: $caller / $method');
      }
      final taskQueue = (await _taskQueueChannel
          .invokeMapMethod<String, Object?>('threadIdentity'))!;
      if (taskQueue['pid'] != pid ||
          taskQueue['main'] != false ||
          taskQueue['tid'] == method['tid'] ||
          taskQueue['tid'] == caller) {
        throw StateError('Unexpected $label TaskQueue threading: $taskQueue');
      }
      observations.add({
        'caller_tid': caller,
        'ffi_tid': identity.getInt64('tid'),
        'ffi_main': identity.getBool('main'),
        'method_tid': method['tid'],
        'method_main': method['main'],
        'task_queue_tid': taskQueue['tid'],
        'task_queue_main': taskQueue['main'],
        'task_queue_pid': taskQueue['pid'],
        'pid': pid,
      });
      await Future<void>.delayed(const Duration(milliseconds: 1));
    }
    final cases = <(String, String, bool)>[];
    for (final payload in b.payloads.keys) {
      for (final mode in [
        'method',
        'method-task-queue',
        'default-growth',
        'preallocated',
        'reuse',
      ]) {
        for (final full in [false, true]) {
          cases.add((payload, mode, full));
        }
      }
    }
    final rows = <Map<String, Object?>>[];
    final offset = trial * 53 % cases.length;
    final ordered = [...cases.skip(offset), ...cases.take(offset)];
    for (final (payload, mode, full) in ordered) {
      await b.boundary();
      final size = b.prepared[payload]!.toBytes().length;
      final capacity = mode == 'preallocated' && size > 256 ? size : 256;
      final isMethod = mode == 'method' || mode == 'method-task-queue';
      final route = isMethod ? mode : 'ffi';
      final channel = mode == 'method' ? _channel : _taskQueueChannel;
      final construct = mode != 'reuse';
      // Check every mode's complete echo before timing. Reserved buffers also
      // must produce byte-identical wire data to the default builder.
      final check = b.build(b.payloads[payload]!, initialCapacity: capacity);
      if (base64Encode(check.toBytes()) !=
          base64Encode(b.prepared[payload]!.toBytes())) {
        throw StateError('Capacity wire mismatch: $payload/$mode');
      }
      final echo = isMethod
          ? await channel.invokeMethod<Object>('echo', b.payloads[payload])
          : materialize(await b.local.call('echo', check));
      if (payloadChecksum(echo) != b.expected[payload]) {
        throw StateError('Complete echo mismatch: $payload/$mode');
      }
      final count = size < 1024
          ? 600
          : size < 65536
          ? 150
          : 60;
      final row = await b.sample(
        route,
        payload,
        construct,
        count,
        1,
        full: full,
        initialCapacity: capacity,
      );
      row.addAll({
        'isolate': label,
        'capacity_mode': mode,
        'checksum': true,
        'initial_capacity_bytes': route == 'ffi' && construct ? capacity : null,
        'byte_growth_required': route == 'ffi' && construct
            ? size > capacity
            : null,
      });
      rows.add(row);
      await Future<void>.delayed(const Duration(milliseconds: 20));
      if (rows.length % 32 == 0) {
        print(
          'FLEX_RPC_BENCHMARK_PROGRESS $label ${rows.length}/${cases.length}',
        );
      }
    }
    await b.boundary();
    final keyLookup = measureKeys(b.flex, label, trial);
    return {
      'isolate': label,
      'threads': observations,
      'results': rows,
      'key_lookup': keyLookup,
    };
  } finally {
    await b.flex.close();
  }
}

Future<void> runIsolateBenchmark() async {
  try {
    if (!Platform.isAndroid) throw UnsupportedError('Android benchmark only');
    final token = RootIsolateToken.instance!;
    final trial = (await _channel.invokeMethod<int>('trial'))!;
    print('FLEX_RPC_BENCHMARK_READY');
    final results = <Map<String, Object?>>[];
    // Alternate which isolate runs first across independent app starts.
    for (final background in trial.isEven ? [false, true] : [true, false]) {
      results.add(
        background
            ? await Isolate.run(() => measureIsolate(trial, token))
            : await measureIsolate(trial, null),
      );
    }
    final report = {
      'runtime': Platform.version,
      'platform': Platform.operatingSystem,
      'results': [for (final result in results) ...(result['results'] as List)],
      'key_lookup': [
        for (final result in results) ...(result['key_lookup'] as List),
      ],
      'isolate_topology': [
        for (final result in results)
          {'isolate': result['isolate'], 'threads': result['threads']},
      ],
      'checksum': true,
    };
    await _channel.invokeMethod<void>('report', jsonEncode(report));
    print('FLEX_RPC_BENCHMARK_FILE');
  } catch (error, stack) {
    print('FLEX_BENCHMARK_FAIL isolate $error $stack');
  }
}
