// ignore_for_file: avoid_print
import 'package:flex_bootstrap/flex.dart';
import 'stream_contract.dart';

Future<void> main(List<String> args) async {
  final flex = Flex(libraryPath: args.single);
  await streamContract(args.single);
  await flex.close();
  print('DART_STREAM_PASS');
}
