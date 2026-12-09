// ignore_for_file: avoid_print
import 'dart:convert';
import 'dart:io';
import 'package:flex_bootstrap/flex.dart';
import 'package:flex_bootstrap/flex_bootstrap.dart';
import 'remote_contract.dart';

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

  await flex.register('platform.async', (call) async {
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
    await remoteContract(args[0]);
    await flex.close();
    await binding.command(7, handle: host.handle);
  } finally {
    child?.kill();
    if (child != null) await child!.exitCode;
    await directory.delete(recursive: true);
  }
}
