// ignore_for_file: avoid_print
import 'dart:convert';
import 'dart:developer';
import 'dart:io';
import 'package:flex_bootstrap/flex.dart';

Object? _sink;

@pragma('vm:never-inline')
void consume(Object? value) {
  _sink = value;
}

final class DataBenchmark {
  late final FlexMap map;
  final ascii = 'field_063';
  final unicode = '设置😀_063';
  late final FlexKey asciiKey, unicodeKey;
  late final int asciiIndex, unicodeIndex;
  late final FlexInt64List numbers;
  final normal = <String, int>{};

  DataBenchmark(String? path) {
    map = Flex(libraryPath: path).buildMap((m) {
      for (var i = 0; i < 128; i++) {
        final suffix = i.toString().padLeft(3, '0');
        m.putInt64('field_$suffix', i);
        m.putInt64('设置😀_$suffix', i);
        normal['field_$suffix'] = i;
      }
      m.putString('text', 'a sufficiently long native UTF8 string 你好 😀');
      m.putInt64List('numbers', List.generate(128, (i) => i));
    });
    asciiKey = FlexKey(ascii);
    unicodeKey = FlexKey(unicode);
    asciiIndex = map.indexOf(ascii);
    unicodeIndex = map.indexOf(unicode);
    numbers = map.getInt64List('numbers');
  }

  static const scenarios = [
    'loop',
    'dart-map',
    'ascii',
    'unicode',
    'prepared-ascii',
    'prepared-unicode',
    'indexed-ascii',
    'indexed-unicode',
    'locate-read',
    'typed-list',
    'string-view',
    'string-convert',
    'encode-control',
  ];

  int run(String scenario, int n) {
    var sum = 0;
    // Select outside the measured inner loop.
    switch (scenario) {
      case 'loop':
        for (var i = 0; i < n; i++) {
          sum += 63;
          consume(sum);
        }
      case 'dart-map':
        for (var i = 0; i < n; i++) {
          sum += normal[ascii]!;
          consume(sum);
        }
      case 'ascii':
        for (var i = 0; i < n; i++) {
          sum += map.getInt64(ascii);
          consume(sum);
        }
      case 'unicode':
        for (var i = 0; i < n; i++) {
          sum += map.getInt64(unicode);
          consume(sum);
        }
      case 'prepared-ascii':
        for (var i = 0; i < n; i++) {
          sum += map.getInt64(asciiKey);
          consume(sum);
        }
      case 'prepared-unicode':
        for (var i = 0; i < n; i++) {
          sum += map.getInt64(unicodeKey);
          consume(sum);
        }
      case 'indexed-ascii':
        for (var i = 0; i < n; i++) {
          sum += map.getInt64At(asciiIndex);
          consume(sum);
        }
      case 'indexed-unicode':
        for (var i = 0; i < n; i++) {
          sum += map.getInt64At(unicodeIndex);
          consume(sum);
        }
      case 'locate-read':
        for (var i = 0; i < n; i++) {
          sum += map.getInt64At(map.indexOf(ascii));
          consume(sum);
        }
      case 'typed-list':
        for (var i = 0; i < n; i++) {
          sum += numbers.get(63);
          consume(sum);
        }
      case 'string-view':
        for (var i = 0; i < n; i++) {
          final v = map.getString('text');
          sum += v.length;
          consume(v);
        }
      case 'string-convert':
        for (var i = 0; i < n; i++) {
          final v = map.getString('text').toString();
          sum += v.length;
          consume(v);
        }
      case 'encode-control':
        for (var i = 0; i < n; i++) {
          final v = utf8.encode(unicode);
          sum += v.length;
          consume(v);
        }
      default:
        throw ArgumentError(scenario);
    }
    if (_sink == null) throw StateError('sink');
    return sum;
  }
}

void registerDataBenchmark(String? path) {
  final bench = DataBenchmark(path);
  registerExtension('ext.flex.benchmark', (method, parameters) async {
    final scenario = parameters['scenario']!;
    final n = int.parse(parameters['iterations'] ?? '20000');
    if (n < 1 || n > 2000000) throw ArgumentError('iterations');
    final timer = Stopwatch()..start();
    final sum = bench.run(scenario, n);
    timer.stop();
    return ServiceExtensionResponse.result(
      jsonEncode({
        'scenario': scenario,
        'iterations': n,
        'elapsed_us': timer.elapsedMicroseconds,
        'checksum': sum,
        'runtime': Platform.version,
      }),
    );
  });
  print('FLEX_BENCHMARK_READY');
}

void main(List<String> args) {
  final b = DataBenchmark(args.single);
  final results = <String, Object>{};
  for (final scenario in DataBenchmark.scenarios) {
    b.run(scenario, 20000);
    final samples = <double>[];
    for (var trial = 0; trial < 7; trial++) {
      final timer = Stopwatch()..start();
      b.run(scenario, 200000);
      timer.stop();
      samples.add(timer.elapsedMicroseconds * 1000 / 200000);
    }
    samples.sort();
    results[scenario] = {
      'median_ns': samples[3],
      'min_ns': samples.first,
      'max_ns': samples.last,
    };
  }
  print(
    jsonEncode({
      'runtime': Platform.version,
      'mode': 'release AOT',
      'map_keys': 258,
      'iterations_per_sample': 200000,
      'samples': 7,
      'results': results,
    }),
  );
}
