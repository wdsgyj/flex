part of '../flex.dart';

/// Copied diagnostics only. These objects hold no runtime resources.
final class FlexDebugLink {
  final String relation, target;

  FlexDebugLink._(Map<String, Object?> v)
    : relation = v['relation'] as String,
      target = v['target'] as String;
}

final class FlexDebugResource {
  final String id, kind, state, detailsJson;
  final List<FlexDebugLink> links;

  FlexDebugResource._(Map<String, Object?> v)
    : id = v['id'] as String,
      kind = v['kind'] as String,
      state = v['state'] as String,
      detailsJson = jsonEncode(v['attributes']),
      links = List.unmodifiable(
        (v['links'] as List).map(
          (v) => FlexDebugLink._(Map<String, Object?>.from(v as Map)),
        ),
      );
}

final class FlexDebugSource {
  final String source;
  final List<FlexDebugResource> resources;
  final String? nextCursor;
  final String eventsJson;
  final int total, collectedMicros;

  FlexDebugSource._(Map<String, Object?> v)
    : source = v['source'] as String,
      resources = _debugResources((v['data'] as Map)['resources']),
      nextCursor = (v['data'] as Map)['nextCursor'] as String?,
      total = ((v['data'] as Map)['total'] as int?) ?? 0,
      collectedMicros = v['collected_us'] as int,
      eventsJson = jsonEncode((v['data'] as Map)['events']);
}

final class FlexDebugMissingSource {
  final String source;
  final int code;

  FlexDebugMissingSource._(Map<String, Object?> v)
    : source = v['source'] as String,
      code = v['code'] as int;
}

final class FlexDebugSnapshot {
  final List<FlexDebugSource> sources;
  final List<FlexDebugMissingSource> missingSources;
  final bool complete;

  FlexDebugSnapshot._(Map<String, Object?> v)
    : sources = List.unmodifiable(
        (v['sources'] as List).map(
          (v) => FlexDebugSource._(Map<String, Object?>.from(v as Map)),
        ),
      ),
      missingSources = List.unmodifiable(
        (v['missingSources'] as List).map(
          (v) => FlexDebugMissingSource._(Map<String, Object?>.from(v as Map)),
        ),
      ),
      complete = v['complete'] as bool;
}

final class FlexDebugRetention {
  final List<FlexDebugResource> resources;
  final bool partial;

  FlexDebugRetention._(Map<String, Object?> v)
    : resources = _debugResources(v['resources']),
      partial = v['partial'] as bool;
}

List<FlexDebugResource> _debugResources(Object? v) => List.unmodifiable(
  ((v as List?) ?? []).map(
    (v) => FlexDebugResource._(Map<String, Object?>.from(v as Map)),
  ),
);

/// Host must opt in with bootstrap `debug.enabled`; peer collection additionally
/// requires `debug.remote` on both sides. Deadlines bound peer collection only.
final class FlexDebug {
  final boot.BootstrapBinding _binding;

  FlexDebug._(String? path)
    : _binding = boot.BootstrapBinding(libraryPath: path);

  Future<Map<String, Object?>> _query(Map<String, Object?> input) async {
    try {
      return Map<String, Object?>.from(
        (await _binding.command(13, input: input)).data as Map,
      );
    } on boot.BootstrapFailure catch (e) {
      throw FlexFailure(e.code);
    }
  }

  Future<FlexDebugSnapshot> snapshot({
    bool includePeers = false,
    String source = '',
    String cursor = '',
    int? limit,
    int? timeoutMillis,
    int eventAfter = 0,
  }) async => FlexDebugSnapshot._(
    await _query({
      'action': 'snapshot',
      'include_peers': includePeers,
      'source': source,
      'cursor': cursor,
      if (limit != null) 'limit': limit,
      if (timeoutMillis != null) 'timeout_ms': timeoutMillis,
      'event_after': eventAfter,
    }),
  );

  Future<Map<String, Object?>> _one(
    String action,
    String id,
    String source,
  ) async {
    final reply = await _query({'action': action, 'id': id, 'source': source});
    final missing = reply['missingSources'] as List;
    if (missing.isNotEmpty)
      throw FlexFailure((missing.first as Map)['code'] as int);
    return Map<String, Object?>.from(
      ((reply['sources'] as List).single as Map)['data'] as Map,
    );
  }

  Future<FlexDebugResource?> inspect(
    String resourceId, {
    String source = '',
  }) async {
    final data = await _one('inspect', resourceId, source),
        row = data['resource'];
    return row == null
        ? null
        : FlexDebugResource._(Map<String, Object?>.from(row as Map));
  }

  Future<FlexDebugRetention> explainRetention(
    String storageId, {
    String source = '',
  }) async =>
      FlexDebugRetention._(await _one('explainRetention', storageId, source));
}
