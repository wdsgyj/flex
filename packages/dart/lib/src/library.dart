import 'dart:ffi';
import 'dart:io';

/// Internal loading policy shared by the data, RPC, worker and finalizer paths.
/// No fallback: an embedded Apple Core must export its symbols to the process.
DynamicLibrary openCoreLibrary(String? path) {
  if (path != null) return DynamicLibrary.open(path);
  if (Platform.isAndroid) return DynamicLibrary.open('libflex_runtime.so');
  if (Platform.isIOS || Platform.isMacOS) return DynamicLibrary.process();
  throw UnsupportedError('This host requires an explicit libraryPath');
}
