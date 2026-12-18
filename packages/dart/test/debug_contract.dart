import 'dart:async';
import 'dart:convert';
import 'package:flex_bootstrap/flex.dart';

void _require(bool v, String why) {
  if (!v) throw StateError('Debug: $why');
}

Future<void> debugContract(String? path) async {
  final flex = Flex(libraryPath: path), debug = flex.debug;
  final completion = Completer<FlexMap>();
  final registration = await flex.registerCall(
    'debug.dart',
    (call) => completion.future.then((_) => call.args),
  );
  final connection = await flex.lookup('debug.dart');
  final args = flex.buildMap((b) => b.putString('secret.key', 'secret.body'));
  final cancel = FlexCancellation();
  final pending = connection.call('secret.method', args, cancellation: cancel);
  // Install the error handler before cancellation.
  final terminal = Future<FlexMap>.value(
    pending,
  ).then<int>((_) => 0, onError: (Object e) => (e as FlexRpcFailure).code);
  final rows = <FlexDebugResource>[];
  var cursor = '';
  for (var i = 0; i < 10000; i++) {
    final report = await debug.snapshot(cursor: cursor, limit: 4);
    _require(
      report.complete && report.sources.length == 1,
      'local completeness',
    );
    final source = report.sources.single;
    _require(source.resources.length <= 4, 'page bound');
    rows.addAll(source.resources);
    if (source.nextCursor == null) break;
    _require(source.nextCursor!.compareTo(cursor) > 0, 'cursor progression');
    cursor = source.nextCursor!;
  }
  for (final kind in [
    'process',
    'context',
    'registration',
    'connection',
    'request',
    'owner',
    'storage',
    'handle',
  ]) {
    _require(rows.any((r) => r.kind == kind), 'missing $kind');
  }
  final text = rows.map((r) => '${r.detailsJson}${r.state}').join();
  _require(!text.contains('secret.'), 'payload/method leaked');
  final request = rows.firstWhere((r) => r.kind == 'request');
  final handle = rows.firstWhere(
    (r) =>
        r.kind == 'handle' &&
        r.links.any((l) => l.relation == 'createdBy' && l.target == request.id),
  );
  final ownerId = handle.links.firstWhere((l) => l.relation == 'holds').target;
  final owner = (await debug.inspect(ownerId))!;
  final storage = owner.links.firstWhere((l) => l.relation == 'holds').target;
  final graph = await debug.explainRetention(storage);
  _require(
    graph.resources.any((r) => r.id == request.id),
    'reverse hold graph',
  );
  cancel.cancel();
  _require(await terminal == 31, 'cancel terminal');
  completion.complete(args);
  await Future<void>.delayed(Duration.zero);
  _require(await debug.inspect(request.id) == null, 'request still present');
  final snapshot = await debug.snapshot();
  final events = jsonDecode(snapshot.sources.single.eventsJson) as Map;
  _require((events['items'] as List).length <= 8, 'event ring page bound');
  await registration.unregister();
  await flex.close();
  // The report remains usable after its source has gone; it owns copied metadata.
  _require(
    owner.kind == 'owner' && graph.resources.isNotEmpty,
    'copied diagnostics',
  );
  // ignore: avoid_print
  print('FLEX_DART_DEBUG_PASS');
}
