// ignore_for_file: avoid_print
import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'package:flex_bootstrap/flex.dart';
import 'package:flex_bootstrap/flex_bootstrap.dart';
import 'remote_contract.dart';
import 'stream_contract.dart';

Future<void> main(List<String> args) async {
  final directory = await Directory('/tmp').createTemp('flex-remote-');
  // createTemp respects umask; enforce the discovery directory's private mode.
  await Process.run('chmod', ['700', directory.path]);
  final config = <String, Object>{
    'realm': 'dart.swift.remote',
    'debug': {'enabled': true, 'remote': true},
    'role': 'host',
    'backend': 'pathname',
    'directory': directory.path,
    'credential': List.filled(32, 59),
  };
  final binding = BootstrapBinding(libraryPath: args[0]);
  final host = await binding.command(1, input: config);
  final flex = Flex(libraryPath: args[0]);
  Process? child;
  Future<void> start() async {
    child = await Process.start(args[1], [], mode: ProcessStartMode.normal);
    child!.stdout.drain<void>();
    child!.stderr.transform(utf8.decoder).listen(stderr.write);
    child!.stdin.writeln(jsonEncode({...config, 'role': 'client'}));
    await child!.stdin.flush();
  }

  await flex.registerCall('platform.async', (call) async {
    switch (call.method) {
      case 'restartRemote':
        await start();
      case 'stopBroker':
        await binding.command(12, handle: host.handle);
      default:
        throw FlexRpcFailure.unknownMethod;
    }
    return call.args;
  });
  try {
    await start();
    for (var i = 0; ; i++) {
      try {
        await flex.lookup('remote.stream');
        break;
      } catch (_) {
        if (i >= 200) rethrow;
        await Future<void>.delayed(const Duration(milliseconds: 10));
      }
    }
    await streamContract(args[0], platform: 'remote');
    final streamConnection = await flex.lookup('remote.stream');
    final payload = flex.buildMap((b) {
      b.putInt64('n', 42);
      b.putString('large', 'x' * 100000);
    });
    final retainedStream = await streamConnection.openStream('normal', payload);
    final retained = await retainedStream.messages.toList();
    await retainedStream.done;
    final prepared = await streamConnection.openStream('hold', payload);
    final running = await streamConnection.openStream('hold', payload);
    final runningFailure = streamFailure(
      38,
      () => running.messages.drain<void>(),
    );
    await Future<void>.delayed(const Duration(milliseconds: 50));
    child!.kill();
    await child!.exitCode;
    await runningFailure;
    await streamFailure(38, () => running.done);
    await streamFailure(37, () => prepared.done);
    checkStream(
      retained.every(
        (map) => map.getString('large').toString().length == 100000,
      ),
      'peer loss invalidated stream owners',
    );
    await start();
    print('REMOTE_STREAM_PASS');
    await remoteContract(args[0]);
    await flex.close();
    await binding.command(7, handle: host.handle);
  } finally {
    child?.kill();
    if (child != null) await child!.exitCode;
    await directory.delete(recursive: true);
  }
}
