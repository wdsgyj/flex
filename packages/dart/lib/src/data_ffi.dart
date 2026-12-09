part of '../flex.dart';

final class _Info extends Struct {
  external Pointer<Uint8> bytes;
  @Uint64()
  external int byteLength;
  @Uint64()
  external int owner;
  @Uint64()
  external int capacity;
  @Uint64()
  external int offset;
  @Uint64()
  external int length;
  @Uint64()
  external int keysOffset;
  @Uint32()
  external int kind;
  @Uint32()
  external int width;
  @Uint32()
  external int keyWidth;
  @Uint32()
  external int reserved;
}

final class _Select extends Struct {
  external Pointer<Uint8> key;
  @Uint64()
  external int keyLength;
  @Uint64()
  external int index;
  @Uint32()
  external int mode;
  @Uint32()
  external int reserved;
}

typedef _ImportN =
    Uint32 Function(
      Uint32,
      Pointer<Uint8>,
      Pointer<Uint8>,
      Uint64,
      Pointer<Void>,
      Uint32,
      Pointer<Uint64>,
    );

typedef _ImportD =
    int Function(
      int,
      Pointer<Uint8>,
      Pointer<Uint8>,
      int,
      Pointer<Void>,
      int,
      Pointer<Uint64>,
    );

final class _Owner implements Finalizable {
  final _Core core;
  final int handle;
  final List<int> limits;
  late final Uint8List bytes;
  late final ByteData data;

  _Owner(this.core, this.handle) : limits = core.resourceLimits() {
    final p = calloc<_Info>();
    try {
      _check(core.info(handle, p));
      bytes = p.ref.bytes.asTypedList(p.ref.byteLength);
      data = ByteData.sublistView(bytes);
      core.finalizer.attach(
        this,
        Pointer<Void>.fromAddress(handle),
        externalSize: p.ref.capacity,
      );
    } catch (_) {
      core.release(handle);
      rethrow;
    } finally {
      calloc.free(p);
    }
  }
}

final class _Core {
  final DynamicLibrary library;
  late final _resourceLimits = library
      .lookupFunction<
        Uint32 Function(Pointer<Uint64>),
        int Function(Pointer<Uint64>)
      >('flex_resource_limits');

  List<int> resourceLimits() {
    final p = calloc<Uint64>(13);
    try {
      _check(_resourceLimits(p));
      return List<int>.of(p.asTypedList(13));
    } finally {
      calloc.free(p);
    }
  }

  late final List<int> instance = _identity(
    (id) => List<int>.of(id.asTypedList(16), growable: false),
  );
  late final NativeFinalizer finalizer = NativeFinalizer(
    library.lookup('flex_data_finalizer'),
  );
  late final info = library
      .lookupFunction<
        Uint32 Function(Uint64, Pointer<_Info>),
        int Function(int, Pointer<_Info>)
      >('flex_data_info');
  late final release = library
      .lookupFunction<Uint32 Function(Uint64), int Function(int)>(
        'flex_data_release',
      );
  late final writerBegin = library
      .lookupFunction<
        Uint32 Function(
          Uint32,
          Pointer<Uint8>,
          Uint32,
          Pointer<Void>,
          Uint64,
          Pointer<_WriteBuffer>,
        ),
        int Function(
          int,
          Pointer<Uint8>,
          int,
          Pointer<Void>,
          int,
          Pointer<_WriteBuffer>,
        )
      >('flex_writer_begin');
  late final writerReserve = library
      .lookupFunction<
        Uint32 Function(Uint64, Uint64, Uint64, Pointer<_WriteBuffer>),
        int Function(int, int, int, Pointer<_WriteBuffer>)
      >('flex_writer_reserve');
  late final writerCommit = library
      .lookupFunction<
        Uint32 Function(Uint64, Uint64, Pointer<Uint64>),
        int Function(int, int, Pointer<Uint64>)
      >('flex_writer_commit');
  late final writerAbort = library
      .lookupFunction<Uint32 Function(Uint64), int Function(int)>(
        'flex_writer_abort',
      );
  late final nativeImport = library.lookupFunction<_ImportN, _ImportD>(
    'flex_data_import',
  );

  _Core(this.library) {
    if (library.lookupFunction<Uint32 Function(), int Function()>(
          'flex_runtime_abi_version',
        )() !=
        1)
      throw const FlexFailure(19);
  }

  T _identity<T>(T Function(Pointer<Uint8>) f) {
    final p = calloc<Uint8>(16);
    try {
      _check(
        library.lookupFunction<
          Uint32 Function(Pointer<Uint8>),
          int Function(Pointer<Uint8>)
        >('flex_runtime_info')(p),
      );
      return f(p);
    } finally {
      calloc.free(p);
    }
  }

  _Node read(Uint8List bytes, int kind) {
    if (bytes.length > resourceLimits()[0]) throw const FlexFailure(13);
    return _identity((id) {
      final input = calloc<Uint8>(bytes.length + 1), out = calloc<Uint64>();
      try {
        input.asTypedList(bytes.length).setAll(0, bytes);
        _check(nativeImport(1, id, input, bytes.length, nullptr, kind, out));
        return _root(_Owner(this, out.value));
      } finally {
        calloc.free(input);
        calloc.free(out);
      }
    });
  }

  _Node build(
    int kind,
    void Function(_Builder) f, {
    int initialCapacity = 256,
  }) => _identity((id) {
    final writer = _Writer(this, id, kind, initialCapacity);
    _Builder? b;
    try {
      final frame = writer.start(kind);
      b = kind == 6
          ? FlexMapBuilder._(writer, frame)
          : FlexListBuilder._(writer, frame);
      f(b);
      if (writer.session.error case final Object error)
        Error.throwWithStackTrace(error, writer.session.stack!);
      b.active = false;
      return _root(_Owner(this, writer.commit(frame)));
    } finally {
      b?.active = false;
      writer.close();
    }
  });
}
