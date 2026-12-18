import 'package:flex_bootstrap/flex.dart';

int _sink = 0;

@pragma('vm:never-inline')
void _consume(int value) {
  _sink = value;
}

// Same immutable buffer, prebuilt query strings and prepared keys for all paths.
// Buffer construction, key preparation and index resolution are outside timing.
List<Map<String, Object?>> measureKeys(Flex flex, String isolate, int trial) {
  final rows = <Map<String, Object?>>[];
  for (final count in [1, 16, 64, 512, 4096]) {
    for (final unicode in [false, true]) {
      final keys = List.generate(
        count,
        (i) => '${unicode ? '设置😀' : 'field'}_${i.toString().padLeft(4, '0')}',
      );
      final map = flex.buildMap((m) {
        for (var i = 0; i < count; i++) {
          m.putInt64(keys[i], i);
        }
      });
      final queryIndex = count * 2 ~/ 3;
      final key = keys[queryIndex];
      final prepared = FlexKey(key);
      final index = map.indexOf(key);
      if (index != queryIndex) throw StateError('Index ordering');
      const modes = [
        'read-key',
        'read-prepared',
        'read-index',
        'locate-read',
        'scan-key',
        'scan-index',
      ];
      // Rotate order across starts to reduce ordering bias.
      final offset = trial % modes.length;
      for (final mode in [...modes.skip(offset), ...modes.take(offset)]) {
        final scan = mode.startsWith('scan-');
        final loops = scan ? (65536 ~/ count) : 20000;
        int run() {
          var sum = 0;
          switch (mode) {
            case 'read-key':
              for (var i = 0; i < loops; i++) {
                sum += map.getInt64(key);
                _consume(sum);
              }
            case 'read-prepared':
              for (var i = 0; i < loops; i++) {
                sum += map.getInt64(prepared);
                _consume(sum);
              }
            case 'read-index':
              for (var i = 0; i < loops; i++) {
                sum += map.getInt64At(index);
                _consume(sum);
              }
            case 'locate-read':
              for (var i = 0; i < loops; i++) {
                sum += map.getInt64At(map.indexOf(key));
                _consume(sum);
              }
            case 'scan-key':
              for (var i = 0; i < loops; i++) {
                for (final key in keys) {
                  sum += map.getInt64(key);
                }
                _consume(sum);
              }
            case 'scan-index':
              for (var i = 0; i < loops; i++) {
                for (var at = 0; at < map.length; at++) {
                  sum += map.getInt64At(at);
                }
                _consume(sum);
              }
          }
          final expected =
              loops * (scan ? count * (count - 1) ~/ 2 : queryIndex);
          if (_sink != expected || sum != expected) {
            throw StateError('Key checksum');
          }
          return sum;
        }

        run();
        final samples = <double>[];
        for (var sample = 0; sample < 9; sample++) {
          final timer = Stopwatch()..start();
          run();
          timer.stop();
          samples.add(timer.elapsedTicks * 1e9 / timer.frequency / loops);
        }
        samples.sort();
        rows.add({
          'isolate': isolate,
          'fields': count,
          'unicode': unicode,
          'mode': mode,
          'samples': samples.length,
          'iterations_per_sample': loops,
          'median_ns': samples[4],
          'min_ns': samples.first,
          'max_ns': samples.last,
          'checksum': true,
        });
      }
    }
  }
  return rows;
}
