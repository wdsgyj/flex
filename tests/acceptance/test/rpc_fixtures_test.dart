import 'dart:io';
import 'package:flex_bootstrap/flex.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flex_acceptance/rpc_fixtures.dart';

void main() {
  test('benchmark fixtures round-trip through both codecs', () {
    final flex = Flex(
      libraryPath:
          '${Directory.current.parent.parent.path}/build/native/libflex_runtime.dylib',
    );
    const codec = StandardMessageCodec();
    final fixtures = rpcPayloads();
    expect(fixtures.length, 23);
    for (final e in fixtures.entries) {
      final map = buildPayload(flex, e.value);
      expect(materialize(map), equals(e.value), reason: e.key);
      expect(
        materialize(flex.readMap(map.toBytes())),
        equals(e.value),
        reason: e.key,
      );
      expect(
        codec.decodeMessage(codec.encodeMessage(e.value)),
        equals(e.value),
        reason: e.key,
      );
      expect(
        payloadChecksum(materialize(map)),
        payloadChecksum(e.value),
        reason: e.key,
      );
    }
    expect((fixtures['blob1024k']!['bytes'] as Uint8List).length, 1 << 20);
    expect(
      buildPayload(flex, fixtures['ascii64k']!).getString('text').length,
      65536,
    );
    expect(
      buildPayload(flex, fixtures['unicode64k']!).getString('text').length,
      65536,
    );
  }, skip: !Platform.isMacOS);
}
