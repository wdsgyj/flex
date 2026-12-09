// ignore_for_file: avoid_print, depend_on_referenced_packages
// Also visible through the Flutter host's shared test symlink; run standalone.
// Controlled ABI probes, not whole-request latency. Handles are returned after
// each operation; Owner/finalizer overhead is intentionally excluded.
import 'dart:convert';
import 'dart:ffi';
import 'dart:io';
import 'package:ffi/ffi.dart';

typedef _Callback = Uint32 Function(Uint64, Uint64);

final class _Select extends Struct {
  external Pointer<Uint8> key;
  @Uint64()
  external int length;
  @Uint64()
  external int index;
  @Uint32()
  external int mode;
  @Uint32()
  external int reserved;
}

void main(List<String> args) {
  final lib = DynamicLibrary.open(args.first);
  final info = lib
      .lookupFunction<
        Uint32 Function(Pointer<Uint8>),
        int Function(Pointer<Uint8>)
      >('flex_runtime_info');
  final build = lib
      .lookupFunction<
        Uint32 Function(
          Uint32,
          Pointer<Uint8>,
          Uint32,
          Pointer<Void>,
          Pointer<NativeFunction<_Callback>>,
          Uint64,
          Pointer<Uint64>,
        ),
        int Function(
          int,
          Pointer<Uint8>,
          int,
          Pointer<Void>,
          Pointer<NativeFunction<_Callback>>,
          int,
          Pointer<Uint64>,
        )
      >('flex_data_build');
  final release = lib
      .lookupFunction<Uint32 Function(Uint64), int Function(int)>(
        'flex_data_release',
      );
  final putInt = lib
      .lookupFunction<
        Uint32 Function(Uint64, Pointer<_Select>, Int64),
        int Function(int, Pointer<_Select>, int)
      >('flex_builder_int64');
  final putString = lib
      .lookupFunction<
        Uint32 Function(Uint64, Pointer<_Select>, Pointer<Uint8>, Uint64),
        int Function(int, Pointer<_Select>, Pointer<Uint8>, int)
      >('flex_builder_string');
  final id = calloc<Uint8>(16),
      out = calloc<Uint64>(),
      select = calloc<_Select>();
  final key = 'n'.toNativeUtf8(),
      textKey = 'text'.toNativeUtf8(),
      value = 'hello 中文😀'.toNativeUtf8();
  info(id);
  int empty(int token, int user) => 0;
  int small(int token, int user) {
    select.ref
      ..mode = 1
      ..key = key.cast()
      ..length = 1;
    var code = putInt(token, select, 42);
    if (code != 0) return code;
    select.ref
      ..key = textKey.cast()
      ..length = 4;
    return putString(token, select, value.cast(), value.length);
  }

  final emptyCb = NativeCallable<_Callback>.isolateLocal(
    empty,
    exceptionalReturn: 29,
  );
  final smallCb = NativeCallable<_Callback>.isolateLocal(
    small,
    exceptionalReturn: 29,
  );
  void invoke(Pointer<NativeFunction<_Callback>> callback) {
    final code = build(1, id, 6, nullptr, callback, 0, out);
    if (code != 0) throw StateError('build $code');
    if (release(out.value) != 0) throw StateError('release');
  }

  var sink = 0;
  final actions = <String, void Function()>{
    'callback-create-close': () {
      final cb = NativeCallable<_Callback>.isolateLocal(
        small,
        exceptionalReturn: 29,
      );
      sink = cb.nativeFunction.address;
      cb.close();
    },
    'identity-lookup-allocate': () {
      final p = calloc<Uint8>(16);
      sink = lib
          .lookupFunction<
            Uint32 Function(Pointer<Uint8>),
            int Function(Pointer<Uint8>)
          >('flex_runtime_info')(p);
      calloc.free(p);
    },
    'identity-cached-symbol-scratch': () {
      sink = info(id);
    },
    'eight-malloc-free': () {
      final pointers = [for (var i = 0; i < 8; i++) calloc<Uint8>(32)];
      for (final p in pointers) {
        sink = p.address;
        calloc.free(p);
      }
    },
    'native-empty-reused-callback': () => invoke(emptyCb.nativeFunction),
    'native-small-reused-callback': () => invoke(smallCb.nativeFunction),
    'native-small-fresh-callback': () {
      final cb = NativeCallable<_Callback>.isolateLocal(
        small,
        exceptionalReturn: 29,
      );
      try {
        invoke(cb.nativeFunction);
      } finally {
        cb.close();
      }
    },
  };
  final rows = <String, Object>{};
  try {
    for (final e in actions.entries) {
      for (var i = 0; i < 100; i++) {
        e.value();
      }
      final times = <double>[];
      for (var batch = 0; batch < 100; batch++) {
        final t = Stopwatch()..start();
        for (var i = 0; i < 50; i++) {
          e.value();
        }
        times.add(t.elapsedTicks * 1e6 / t.frequency / 50);
      }
      times.sort();
      rows[e.key] = {
        'p50_us': times[49],
        'p95_us': times[94],
        'p99_us': times[98],
      };
    }
    // Language finalizers can leave many independent buffers alive. Test this
    // explicitly instead of assuming a quiet heap represents an App workload.
    for (final count in [0, 128, 1024, 3000]) {
      final held = <int>[];
      try {
        for (var i = 0; i < count; i++) {
          final code = build(1, id, 6, nullptr, smallCb.nativeFunction, 0, out);
          if (code != 0) throw StateError('hold $code');
          held.add(out.value);
        }
        final times = <double>[];
        for (var batch = 0; batch < 50; batch++) {
          final t = Stopwatch()..start();
          for (var i = 0; i < 20; i++) {
            invoke(smallCb.nativeFunction);
          }
          times.add(t.elapsedTicks * 1e6 / t.frequency / 20);
        }
        times.sort();
        rows['small-with-$count-live-buffers'] = {
          'p50_us': times[24],
          'p95_us': times[46],
        };
        if (count == 3000 && args.contains('--sample')) {
          print('NATIVE_PROFILE_READY $pid');
          final t = Stopwatch()..start();
          while (t.elapsedMilliseconds < 5000) {
            invoke(smallCb.nativeFunction);
          }
        }
      } finally {
        for (final handle in held) {
          release(handle);
        }
      }
    }
    print(
      jsonEncode({
        'runtime': 'Dart standalone AOT',
        'samples': '100 batches x 50; not Flutter RPC',
        'results': rows,
        'sink': sink != 0,
      }),
    );
  } finally {
    emptyCb.close();
    smallCb.close();
    for (final p in [id, out, select, key, textKey, value]) {
      calloc.free(p);
    }
  }
}
