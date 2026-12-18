// ignore_for_file: avoid_print
import 'package:flex_bootstrap/flex_bootstrap.dart';
import 'package:flex_bootstrap/flex.dart';
import 'dart:async';
import 'dart:io';
import 'rpc_contract.dart';
import 'debug_contract.dart';

Future<void> main(List<String> args) async {
  final binding = BootstrapBinding(libraryPath: args.single);
  final host = await binding.command(
    1,
    input: {
      'realm': 'dart.rpc.test',
      'debug': {'enabled': true},
      'role': 'host',
      'backend': 'local',
      'credential': List.filled(32, 49),
    },
  );
  await rpcContract(args.single);
  await debugContract(args.single);
  final flex = Flex(libraryPath: args.single);
  final value = flex.buildMap((b) => b.putInt64('n', 42));
  await flex.registerCall(
    'shutdown.rpc',
    (call) => Future<FlexMap>.delayed(
      const Duration(milliseconds: 100),
      () => call.args,
    ),
  );
  final connection = await flex.lookup('shutdown.rpc');
  final directory = await Directory.systemTemp.createTemp('flex-rpc-core-');
  try {
    final copy = await File(args.single).copy('${directory.path}/other.dylib');
    final other = Flex(libraryPath: copy.path);
    final foreign = other.buildMap((b) => b.putInt64('foreign', 1));
    await rpcError(19, () => connection.call('hold', foreign));
  } finally {
    await directory.delete(recursive: true);
  }
  final pending = rpcError(34, () => connection.call('hold', value));
  await Future<void>.delayed(const Duration(milliseconds: 2));
  await binding.command(7, handle: host.handle);
  await pending.timeout(const Duration(seconds: 2));
  await flex.close();
  ensure(value.getInt64('n') == 42, 'Shutdown invalidated published data');
  print('DART_RPC_PASS');
}
