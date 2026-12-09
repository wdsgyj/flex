part of '../flex.dart';

/// Connection credentials. Transfer through an App-controlled private channel.
/// Never include the encoded value in logs or Debug output.
final class ClientConfiguration {
  final String _encoded;

  ClientConfiguration.decode(String encoded) : _encoded = encoded;

  String encode() => _encoded;

  @override
  String toString() => 'ClientConfiguration(<private>)';
}

final class CrossProcessOptions {
  final Map<String, Object?> _input;

  CrossProcessOptions.server({
    String? realm,
    String? backend,
    String? directory,
  }) : _input = {
         'role': 'server',
         if (realm != null) 'realm': realm,
         if (backend != null) 'backend': backend,
         if (directory != null) 'directory': directory,
       };

  factory CrossProcessOptions.client({required ClientConfiguration host}) {
    final input = Map<String, Object?>.from(jsonDecode(host._encoded) as Map);
    if (input['role'] != 'client')
      throw const FormatException('Invalid client configuration');
    return CrossProcessOptions._(input);
  }

  CrossProcessOptions._(this._input);
}

/// All instances and language bindings share the process Core lifecycle.
final class FlexRuntime {
  final boot.BootstrapBinding _binding;

  FlexRuntime({String? libraryPath})
    : _binding = boot.BootstrapBinding(libraryPath: libraryPath);

  /// Optional: communication otherwise starts lazily in local mode.
  /// A second active initialization fails; upgrades use enableCrossProcess.
  Future<void> initialize({
    Map<String, Object?> resources = const {},
    bool debugEnabled = false,
    bool debugRemote = false,
    CrossProcessOptions? crossProcess,
  }) async {
    await _binding.command(
      1,
      input: {
        'resources': resources,
        'debug': {'enabled': debugEnabled, 'remote': debugRemote},
      },
    );
    if (crossProcess != null) await enableCrossProcess(crossProcess);
  }

  /// Idempotent for equal effective settings, including simultaneous callers.
  /// Existing local registrations, connections and data remain valid.
  Future<void> enableCrossProcess(CrossProcessOptions options) async {
    await _binding.command(15, input: options._input);
  }

  Future<ClientConfiguration> exportClientConfiguration() async {
    final reply = await _binding.command(16);
    return ClientConfiguration.decode(jsonEncode(reply.data));
  }

  /// Process-wide shutdown, independent of an individual Flex.close().
  Future<void> shutdown() async {
    await _binding.command(17);
  }
}
