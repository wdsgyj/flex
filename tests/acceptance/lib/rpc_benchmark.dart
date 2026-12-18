// ignore_for_file: avoid_print
import 'dart:async';
import 'dart:convert';
import 'dart:developer';
import 'dart:io';
import 'package:flutter/services.dart';
import 'package:flex_bootstrap/flex.dart';
import 'package:flex_bootstrap/flex_bootstrap.dart' as boot;
import 'rpc_fixtures.dart';

const _method = MethodChannel('flex.bench.method');
const _taskQueueMethod = MethodChannel('flex.bench.method.taskqueue');
const _binary = BasicMessageChannel<ByteData>(
  'flex.bench.binary',
  BinaryCodec(),
);
Object? _sink;
List<Uint8List>? _heapPressure;
const _localOnly = bool.fromEnvironment('flex.rpcLocalOnly');
const _unassisted = bool.fromEnvironment('flex.rpcUnassisted');

final class RpcBenchmark {
  final bool localOnly;
  final Flex flex;
  final boot.BootstrapBinding diagnostics;
  late final FlexConnection local, remote, reverse, localReverse;
  final payloads = rpcPayloads();
  final prepared = <String, FlexMap>{};
  final expected = <String, int>{};
  final topology = <String, int>{'caller_pid': pid};

  RpcBenchmark(String? path, {this.localOnly = _localOnly})
    : flex = Flex(libraryPath: path),
      diagnostics = boot.BootstrapBinding(libraryPath: path);

  Future<void> boundary() async {
    if (_unassisted) return;
    if (!localOnly && Platform.isAndroid) {
      var collected = false;
      for (var attempt = 0; attempt < 50; attempt++) {
        final state = await reverse.call('collect', prepared['small']!);
        if (state.getInt64('handles') < 1024 &&
            state.getInt64('capacity') < 64 << 20) {
          collected = true;
          break;
        }
      }
      if (!collected) throw StateError('Remote collection fence');
    }
    Map? state;
    for (var attempt = 0; attempt < 50; attempt++) {
      if (attempt % 10 == 0) {
        if (Platform.isIOS || Platform.isMacOS || Platform.isAndroid) {
          // Embedder low-memory warnings can leave young Dart owners pending.
          // Test-only Dart heap pressure, outside all measured cases.
          _heapPressure = List.generate(64, (_) => Uint8List(512 << 10));
          if (_heapPressure!.length != 64) throw StateError('Heap pressure');
          _heapPressure = null;
        }
        await _method.invokeMethod<void>('caseBoundary');
      }
      await Future<void>.delayed(const Duration(milliseconds: 20));
      state = (await diagnostics.command(8)).data as Map;
      final data = state['data'] as Map;
      if (data['handle_count'] < 1024 && data['capacity'] < 64 << 20) return;
    }
    final data = state?['data'] as Map;
    throw StateError(
      'Collection fence: handles=${data['handle_count']} capacity=${data['capacity']}',
    );
  }

  FlexMap build(Map<String, Object?> input, {int initialCapacity = 256}) =>
      flex.buildMap((b) => fillMap(b, input), initialCapacity: initialCapacity);

  Future<void> initialize() async {
    for (var i = 0; ; i++) {
      try {
        final state = (await diagnostics.command(8)).data as Map;
        if (state['phase'] != 'Ready') {
          throw StateError('Benchmark host not ready');
        }
        local = await flex.lookup('bench.local');
        break;
      } catch (_) {
        if (i >= 200) rethrow;
        await Future<void>.delayed(const Duration(milliseconds: 25));
      }
    }
    if (!localOnly) {
      await flex.registerCall('dart.remote', (call) => call.args);
      for (var i = 0; ; i++) {
        try {
          remote = await flex.lookup('remote.rpc');
          reverse = await flex.lookup('remote.keep');
          break;
        } catch (_) {
          if (i >= 200) rethrow;
          await Future<void>.delayed(const Duration(milliseconds: 25));
        }
      }
    }
    for (final e in payloads.entries) {
      if (Platform.isIOS &&
          const bool.fromEnvironment('flex.deviceBenchmark')) {
        _progress('FLEX_RPC_BENCHMARK_FIXTURE ${e.key}');
      }
      prepared[e.key] = build(e.value);
      expected[e.key] = payloadChecksum(e.value);
      if (payloadChecksum(materialize(prepared[e.key]!)) != expected[e.key]) {
        throw StateError('Fixture roundtrip ${e.key}');
      }
    }
    if (!localOnly) {
      localReverse = await flex.lookup('bench.reverse');
      await localReverse.call('prepare', prepared['small']!);
      await reverse.call('prepare', prepared['small']!);
      if (Platform.isAndroid) {
        topology['native_pid'] = (await _method.invokeMethod<int>(
          'processId',
        ))!;
        topology['remote_pid'] = (await reverse.call(
          'identity',
          prepared['small']!,
        )).getInt64('pid');
        if (topology['native_pid'] != pid || topology['remote_pid'] == pid) {
          throw StateError('Benchmark processes do not match topology');
        }
      }
    }
  }

  void consume(Object result, String payload, bool full) {
    if (full) {
      _sink = result is FlexMap ? materialize(result) : result;
    } else {
      final n = result is FlexMap ? result.getInt64('n') : (result as Map)['n'];
      if (n != 42) throw StateError('Result $payload');
      _sink = result;
    }
  }

  Future<void> operation(
    String route,
    String payload,
    bool construct, {
    bool full = false,
    int initialCapacity = 256,
  }) async {
    if (route == 'method' || route == 'method-task-queue') {
      final channel = route == 'method' ? _method : _taskQueueMethod;
      final result = await channel.invokeMapMethod<String, Object?>(
        'echo',
        payloads[payload],
      );
      if (result == null) throw StateError('Method result');
      consume(result, payload, full);
      return;
    }
    if (route == 'codec') {
      const codec = StandardMessageCodec();
      consume(
        codec.decodeMessage(codec.encodeMessage(payloads[payload]))!,
        payload,
        full,
      );
      return;
    }
    final args = construct
        ? build(payloads[payload]!, initialCapacity: initialCapacity)
        : prepared[payload]!;
    if (route == 'build') {
      consume(args, payload, full);
    } else if (route == 'binary') {
      final bytes = args.toBytes();
      final result = await _binary.send(ByteData.sublistView(bytes));
      if (result == null) throw StateError('Binary result');
      consume(
        flex.readMap(
          result.buffer.asUint8List(result.offsetInBytes, result.lengthInBytes),
        ),
        payload,
        full,
      );
    } else {
      final connection = route == 'ffi-reverse'
          ? localReverse
          : route == 'ffi'
          ? local
          : route == 'reverse'
          ? reverse
          : remote;
      final result = await connection.call(
        route == 'reverse' ? 'roundtrip' : 'echo',
        args,
      );
      consume(result, payload, full);
    }
  }

  Future<Map<String, Object?>> sample(
    String route,
    String payload,
    bool construct,
    int n,
    int concurrency, {
    int warmups = 30,
    bool full = false,
    int initialCapacity = 256,
  }) async {
    for (var i = 0; i < warmups; i++) {
      await operation(
        route,
        payload,
        construct,
        full: full,
        initialCapacity: initialCapacity,
      );
    }
    final before = await _method.invokeMapMethod<String, Object?>('metrics');
    final times = <double>[];
    final total = Stopwatch()..start();
    Future<void> worker(int count) async {
      for (var i = 0; i < count; i++) {
        final t = Stopwatch()..start();
        await operation(
          route,
          payload,
          construct,
          full: full,
          initialCapacity: initialCapacity,
        );
        times.add(t.elapsedTicks * 1e6 / t.frequency);
      }
    }

    await Future.wait(
      List.generate(
        concurrency,
        (i) => worker(n ~/ concurrency + (i < n % concurrency ? 1 : 0)),
      ),
    );
    total.stop();
    if (full && payloadChecksum(_sink) != expected[payload]) {
      throw StateError('Checksum $payload');
    }
    final after = await _method.invokeMapMethod<String, Object?>('metrics');
    times.sort();
    double percentile(double p) =>
        times[((times.length * p).ceil() - 1).clamp(0, times.length - 1)];
    return {
      'route': route,
      'payload': payload,
      'construction': construct,
      'initial_capacity_bytes': construct && route == 'ffi'
          ? initialCapacity
          : null,
      'consumption': full ? 'materialize-all' : 'read-n',
      'samples': n,
      'concurrency': concurrency,
      'p50_us': percentile(.5),
      'p95_us': percentile(.95),
      'p99_us': percentile(.99),
      'ops_per_second': n * 1e6 / total.elapsedMicroseconds,
      'wire_bytes': prepared[payload]!.toBytes().length,
      'before': before,
      'after': after,
      'dart_rss_bytes': ProcessInfo.currentRss,
    };
  }

  // Pure synchronous construction, including initial allocation and validation.
  // Sizing/checksum/export are outside timers. Only byte-buffer growth is avoided;
  // language collections and metadata accounting can still grow in both modes.
  Future<List<Map<String, Object?>>> capacitySamples(int trial) async {
    final rows = <Map<String, Object?>>[];
    for (final entry in payloads.entries) {
      final values = entry.value.values.toList();
      for (final root in ['map', 'list']) {
        await boundary();
        Object build(int? capacity) {
          if (root == 'map') {
            return capacity == null
                ? flex.buildMap((b) => fillMap(b, entry.value))
                : flex.buildMap(
                    (b) => fillMap(b, entry.value),
                    initialCapacity: capacity,
                  );
          }
          return capacity == null
              ? flex.buildList((b) => fillList(b, values))
              : flex.buildList(
                  (b) => fillList(b, values),
                  initialCapacity: capacity,
                );
        }

        Uint8List wire(Object value) =>
            value is FlexMap ? value.toBytes() : (value as FlexList).toBytes();
        final reference = wire(build(null));
        final size = reference.length, capacity = size < 256 ? 256 : size;
        final modes = trial.isEven
            ? ['default-growth', 'preallocated']
            : ['preallocated', 'default-growth'];
        for (final mode in modes) {
          await boundary();
          final initial = mode == 'default-growth' ? null : capacity;
          final check = build(initial), encoded = wire(check);
          if (encoded.length != reference.length) {
            throw StateError('Capacity wire length');
          }
          for (var i = 0; i < encoded.length; i++) {
            if (encoded[i] != reference[i]) {
              throw StateError('Capacity wire differs');
            }
          }
          final expectedValue = root == 'map' ? entry.value : values;
          if (payloadChecksum(materialize(check)) !=
              payloadChecksum(expectedValue)) {
            throw StateError('Capacity checksum ${entry.key}/$root/$mode');
          }
          final count = size < 1024
              ? 600
              : size < 65536
              ? 150
              : 60;
          for (var i = 0; i < 30; i++) {
            _sink = build(initial);
          }
          final before = await _method.invokeMapMethod<String, Object?>(
            'metrics',
          );
          final times = <double>[], total = Stopwatch()..start();
          for (var i = 0; i < count; i++) {
            final timer = Stopwatch()..start();
            _sink = build(initial);
            timer.stop();
            times.add(timer.elapsedTicks * 1e6 / timer.frequency);
          }
          total.stop();
          final after = await _method.invokeMapMethod<String, Object?>(
            'metrics',
          );
          if (payloadChecksum(materialize(_sink!)) !=
              payloadChecksum(expectedValue)) {
            throw StateError('Capacity result');
          }
          times.sort();
          double percentile(double p) => times[(times.length * p).ceil() - 1];
          rows.add({
            'root': root, 'payload': entry.key, 'capacity_mode': mode,
            'initial_capacity_bytes': initial ?? 256, 'wire_bytes': size,
            // Derived from the actual same-build wire length, not an allocation counter.
            'byte_growth_required': size > (initial ?? 256),
            'samples': count, 'warmups': 30, 'p50_us': percentile(.5),
            'p95_us': percentile(.95), 'p99_us': percentile(.99),
            'ops_per_second': count * total.frequency / total.elapsedTicks,
            'before': before, 'after': after, 'checksum': true,
          });
          await Future<void>.delayed(const Duration(milliseconds: 20));
          _progress(
            'FLEX_RPC_BENCHMARK_CAPACITY ${rows.length}/92 ${entry.key}/$root/$mode',
          );
        }
      }
    }
    return rows;
  }

  Future<Map<String, Object>> dataSamples() async {
    final map = prepared['map512']!, key = FlexKey('field_255');
    final numbers = prepared['typed2048']!.getInt64List('numbers');
    final actions = <String, Object? Function()>{
      'local-sync-call': () {
        final r = local.call('echo', prepared['small']!);
        if (r is! FlexMap) {
          throw StateError('Expected synchronous native handler');
        }
        return r.getInt64('n');
      },
      'partial-string-key': () => map.getInt64('field_255'),
      'partial-prepared-key': () => map.getInt64(key),
      'key-prepare-and-read': () => map.getInt64(FlexKey('field_255')),
      'map-traversal': () {
        var sum = 0;
        for (final k in map.keys) {
          sum += map.getInt64(k.toString());
        }
        return sum;
      },
      'typed-list-traversal': () {
        var sum = 0;
        for (var i = 0; i < numbers.length; i++) {
          sum += numbers.get(i);
        }
        return sum;
      },
      'final-string-convert': () =>
          prepared['small']!.getString('text').toString(),
    };
    final rows = <String, Object>{};
    for (final e in actions.entries) {
      // Keep allocation-heavy traversal batches small. Let finalizers run
      // between batches outside timers; child views share the root owner.
      final ops = e.key == 'map-traversal' ? 1 : 20;
      for (var i = 0; i < 50; i++) {
        await boundary();
        _sink = e.value();
      }
      final times = <double>[];
      final batches = _localOnly ? 50 : 100;
      for (var trial = 0; trial < batches; trial++) {
        await boundary();
        final t = Stopwatch()..start();
        for (var i = 0; i < ops; i++) {
          _sink = e.value();
        }
        times.add(t.elapsedTicks * 1e6 / t.frequency / ops);
      }
      times.sort();
      rows[e.key] = {
        'p50_us': times[(times.length * .5).ceil() - 1],
        'p95_us': times[(times.length * .95).ceil() - 1],
        'p99_us': times[(times.length * .99).ceil() - 1],
        'batches': batches,
        'ops_per_batch': ops,
      };
    }
    return rows;
  }
}

void _progress(String line) {
  print(line);
  if (Platform.isIOS && const bool.fromEnvironment('flex.deviceBenchmark')) {
    File(
      '${Directory.systemTemp.path}/flex-rpc-benchmark.log',
    ).writeAsStringSync('$line\n', mode: FileMode.append);
  }
}

Future<void> runRpcBenchmark(String? path) async {
  if (Platform.isIOS && const bool.fromEnvironment('flex.deviceBenchmark')) {
    await File(
      '${Directory.systemTemp.path}/flex-rpc-benchmark.log',
    ).writeAsString('FLEX_RPC_BENCHMARK_START\n');
  }
  var stage = 'initialize';
  try {
    final cold = Stopwatch()..start();
    final b = RpcBenchmark(path);
    await b.initialize();
    final ready = cold.elapsedMicroseconds;
    _progress('FLEX_RPC_BENCHMARK_READY');
    if (const bool.fromEnvironment('flex.rpcProfile')) {
      registerExtension('ext.flex.rpcBenchmark', (method, p) async {
        final row = await b.sample(
          p['route']!,
          p['payload']!,
          p['construct'] == 'true',
          int.parse(p['n'] ?? '100'),
          1,
          warmups: int.parse(p['warmups'] ?? '0'),
          full: p['full'] == 'true',
        );
        return ServiceExtensionResponse.result(jsonEncode(row));
      });
      _progress('FLEX_RPC_PROFILE_READY');
      return;
    }
    // Rotate order between independent starts to reduce fixed-order bias.
    final rows = <Map<String, Object?>>[];
    final trial = (_localOnly || Platform.isAndroid)
        ? await _method.invokeMethod<int>('trial') ?? 0
        : int.tryParse(Platform.environment['FLEX_BENCH_TRIAL'] ?? '') ?? 0;
    final cases = <(String, String, bool, bool)>[];
    for (final route in [
      'method',
      'binary',
      'ffi',
      if (!_localOnly) 'socket',
      'build',
      'codec',
    ]) {
      for (final payload in b.payloads.keys) {
        for (final full in [false, true]) {
          for (final construct in [false, true]) {
            if (['method', 'build', 'codec'].contains(route) && !construct) {
              continue;
            }
            cases.add((route, payload, construct, full));
          }
        }
      }
    }
    // Validate complete echoes before timing partial reads.
    for (final route in [
      'method',
      'binary',
      'ffi',
      if (!_localOnly) 'socket',
    ]) {
      for (final payload in b.payloads.keys) {
        await b.operation(route, payload, true, full: true);
        if (payloadChecksum(_sink) != b.expected[payload]) {
          throw StateError('Complete echo $route/$payload');
        }
      }
    }
    final offset = trial * 53 % cases.length;
    final ordered = [...cases.skip(offset), ...cases.take(offset)];
    for (final (route, payload, construct, full) in ordered) {
      await b.boundary();
      final size = b.prepared[payload]!.toBytes().length;
      final count = size < 1024
          ? 600
          : size < 65536
          ? 150
          : 60;
      try {
        rows.add(
          await b.sample(route, payload, construct, count, 1, full: full),
        );
      } catch (e) {
        final metrics = await _method.invokeMapMethod<String, Object?>(
          'metrics',
        );
        final state = (await b.diagnostics.command(8)).data as Map;
        throw StateError(
          'Case $route/$payload construct=$construct full=$full rss=${ProcessInfo.currentRss} native=$metrics handles=${(state['data'] as Map)['handle_count']} capacity=${(state['data'] as Map)['capacity']}: $e',
        );
      }
      // Allow pending finalizers/engine idle tasks outside latency samples.
      await Future<void>.delayed(const Duration(milliseconds: 20));
      if ((_localOnly || Platform.isAndroid) && rows.length % 32 == 0) {
        _progress('FLEX_RPC_BENCHMARK_PROGRESS ${rows.length}/${cases.length}');
      }
    }
    for (final route in [
      'ffi',
      if (!_localOnly) ...['ffi-reverse', 'socket', 'reverse'],
    ]) {
      await b.boundary();
      rows.add(await b.sample(route, 'small', false, 400, 4));
    }
    await b.boundary();
    stage = 'capacity';
    final capacityRows = await b.capacitySamples(trial);
    await b.boundary();
    stage = 'data-microbenchmarks';
    final dataRows = await b.dataSamples();
    final report = jsonEncode({
      'local_only': _localOnly,
      'topology': b.topology,
      'runtime': Platform.version,
      'platform': Platform.operatingSystem,
      'ready_us': ready,
      'results': rows,
      'capacity_results': capacityRows,
      'data': dataRows,
      'checksum': _sink != null,
    });
    if (_localOnly || Platform.isAndroid) {
      if (Platform.isIOS &&
          const bool.fromEnvironment('flex.deviceBenchmark')) {
        final file = File(
          '${Directory.systemTemp.path}/flex-rpc-benchmark.json',
        );
        final staging = File('${file.path}.tmp');
        await staging.writeAsString(report, flush: true);
        await staging.rename(file.path);
        _progress('FLEX_RPC_BENCHMARK_FILE');
        return;
      }
      if (Platform.isAndroid) {
        // Physical devices can drop a burst of logcat chunks. The test host
        // writes the complete result after timing; uninstall removes the file.
        await _method.invokeMethod<void>('report', report);
        _progress('FLEX_RPC_BENCHMARK_FILE');
        return;
      }
      // logcat limits each entry; numbered chunks detect missing/truncated logs.
      final encoded = base64Encode(utf8.encode(report));
      // Unified Apple logs escape backslashes and bound each entry as well.
      const size = 800;
      final count = (encoded.length + size - 1) ~/ size;
      for (var i = 0; i < count; i++) {
        final end = ((i + 1) * size).clamp(0, encoded.length);
        _progress(
          'FLEX_RPC_BENCHMARK_CHUNK $i/$count ${encoded.substring(i * size, end)}',
        );
      }
      _progress('FLEX_RPC_BENCHMARK_DONE');
    } else {
      _progress('FLEX_RPC_BENCHMARK_RESULT $report');
    }
  } catch (e, st) {
    _progress('FLEX_BENCHMARK_FAIL stage=$stage $e $st');
    if (Platform.isIOS && const bool.fromEnvironment('flex.deviceBenchmark')) {
      await File(
        '${Directory.systemTemp.path}/flex-rpc-benchmark.error',
      ).writeAsString('stage=$stage $e $st', flush: true);
    }
  }
}
