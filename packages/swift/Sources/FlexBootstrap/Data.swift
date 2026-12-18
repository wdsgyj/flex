import Foundation

#if canImport(FlexRuntime)
  import FlexRuntime
#else
  import CFlexRuntime
#endif

public struct FlexFailure: Error, Sendable, Equatable {
  public let code: UInt32

  public init(_ code: UInt32) { self.code = code }
}

public enum FlexType: Int, Sendable {
  case nullValue, boolValue, int64, float64, string, bytes, map, list, int64List, float64List
}

private func check(_ code: UInt32) throws { if code != 0 { throw FlexFailure(code) } }

private func validate(_ value: String, key: Bool = false, maxBytes: Int = Int.max) throws {
  var it = value.utf16.makeIterator()
  var count = 0
  while let c = it.next() {
    if key && c == 0 { throw FlexFailure(25) }
    if c >= 0xd800 && c <= 0xdbff {
      guard let lo = it.next(), lo >= 0xdc00 && lo <= 0xdfff else { throw FlexFailure(25) }
      count += 4
    } else if c >= 0xdc00 && c <= 0xdfff {
      throw FlexFailure(25)
    } else {
      count += c < 128 ? 1 : c < 2048 ? 2 : 3
    }
    if count > maxBytes { throw FlexFailure(13) }
  }
}

public struct FlexKey: Sendable {
  fileprivate let bytes: [UInt8]

  public init(_ value: String) throws {
    try validate(value, key: true)
    bytes = Array(value.utf8)
  }
}

private final class Owner: @unchecked Sendable {
  let limits = ResourceLimits()
  let handle: UInt64, bytes: UnsafePointer<UInt8>, count: Int

  init(_ handle: UInt64) throws {
    var info = FlexDataInfo()
    do { try check(flex_data_info(handle, &info)) } catch {
      _ = flex_data_release(handle)
      throw error
    }
    self.handle = handle
    bytes = info.bytes!
    count = Int(info.byte_length)
  }

  deinit { _ = flex_data_release(handle) }
}

private struct Node: Sendable {
  let owner: Owner, at: Int, width: Int, count: Int, kind: Int, keys: Int, keyWidth: Int

  init(
    _ owner: Owner, _ at: Int, _ width: Int, _ count: Int, _ kind: Int, _ keys: Int = 0,
    _ keyWidth: Int = 0
  ) {
    self.owner = owner
    self.at = at
    self.width = width
    self.count = count
    self.kind = kind
    self.keys = keys
    self.keyWidth = keyWidth
  }
}

private func u(_ o: Owner, _ at: Int, _ w: Int) -> UInt64 {
  withExtendedLifetime(o) {
    let p = UnsafeRawPointer(o.bytes.advanced(by: at))
    switch w {
    case 1: return UInt64(p.load(as: UInt8.self))
    case 2: return UInt64(UInt16(littleEndian: p.loadUnaligned(as: UInt16.self)))
    case 4: return UInt64(UInt32(littleEndian: p.loadUnaligned(as: UInt32.self)))
    default: return UInt64(littleEndian: p.loadUnaligned(as: UInt64.self))
    }
  }
}

private func integer(_ o: Owner, _ at: Int, _ w: Int) -> Int64 {
  let n = u(o, at, w)
  return Int64(bitPattern: n << (64 - w * 8)) >> (64 - w * 8)
}

private func floating(_ o: Owner, _ at: Int, _ w: Int) -> Double {
  w == 4 ? Double(Float(bitPattern: UInt32(u(o, at, 4)))) : Double(bitPattern: u(o, at, 8))
}

private func kind(_ t: Int) throws -> Int {
  switch t {
  case 0: return 0
  case 26: return 1
  case 1, 6: return 2
  case 3, 8: return 3
  case 5: return 4
  case 25: return 5
  case 9: return 6
  case 10: return 7
  case 11, 16, 19, 22: return 8
  case 13, 18, 21, 24: return 9
  default: throw FlexFailure(21)
  }
}

private func decode(_ o: Owner, _ slot: Int, _ parent: Int, _ packed: Int) throws -> Node {
  let t = packed >> 2
  let w = 1 << (packed & 3)
  let k = try kind(t)
  if [0, 1, 3, 26].contains(t) { return Node(o, slot, parent, 0, k) }
  let at = slot - Int(u(o, slot, parent))
  if t == 6 || t == 8 { return Node(o, at, w, 0, k) }
  let fixed: Int
  switch t {
  case 16, 18: fixed = 2
  case 19, 21: fixed = 3
  case 22, 24: fixed = 4
  default: fixed = 0
  }
  let length = fixed == 0 ? Int(u(o, at - w, w)) : fixed
  if t == 9 {
    let s = at - 3 * w
    return Node(o, at, w, length, k, s - Int(u(o, s, w)), Int(u(o, s + w, w)))
  }
  return Node(o, at, w, length, k)
}

private func root(_ owner: Owner) throws -> Node {
  let end = owner.count
  let w = Int(u(owner, end - 1, 1))
  return try decode(owner, end - 2 - w, w, Int(u(owner, end - 2, 1)))
}

private func index(_ n: Node, _ i: Int) throws -> Int {
  guard i >= 0 && i < n.count else { throw FlexFailure(24) }
  return i
}

private func packed(_ n: Node, _ i: Int) -> Int {
  n.kind == 8 ? 4 : n.kind == 9 ? 12 : Int(u(n.owner, n.at + n.count * n.width + i, 1))
}

private func child(_ n: Node, _ i: Int) throws -> Node {
  _ = try index(n, i)
  return try decode(n.owner, n.at + i * n.width, n.width, packed(n, i))
}

private func typed(_ n: Node, _ i: Int, _ type: Int) throws -> Node {
  let c = try child(n, i)
  guard c.kind == type else { throw FlexFailure(22) }
  return c
}

private func intAt(_ n: Node, _ i: Int) throws -> Int64 {
  _ = try index(n, i)
  let p = packed(n, i)
  let t = p >> 2
  let s = n.at + i * n.width
  if t == 1 { return integer(n.owner, s, n.width) }
  if t == 6 { return integer(n.owner, s - Int(u(n.owner, s, n.width)), 1 << (p & 3)) }
  throw FlexFailure(22)
}

private func floatAt(_ n: Node, _ i: Int) throws -> Double {
  _ = try index(n, i)
  let p = packed(n, i)
  let t = p >> 2
  let s = n.at + i * n.width
  if t == 3 { return floating(n.owner, s, n.width) }
  if t == 8 { return floating(n.owner, s - Int(u(n.owner, s, n.width)), 1 << (p & 3)) }
  throw FlexFailure(22)
}

private func boolAt(_ n: Node, _ i: Int) throws -> Bool {
  _ = try index(n, i)
  guard packed(n, i) >> 2 == 26 else { throw FlexFailure(22) }
  return u(n.owner, n.at + i * n.width, n.width) == 1
}

private func compare<S: Sequence>(_ o: Owner, _ at: Int, _ query: S, _ budget: inout Int) throws
  -> Int where S.Element == UInt8
{
  try withExtendedLifetime(o) {
    var pos = at
    for b in query {
      budget -= 1
      if budget < 0 { throw FlexFailure(13) }
      let a = o.bytes[pos]
      pos += 1
      if a != b { return Int(a) - Int(b) }
    }
    budget -= 1
    if budget < 0 { throw FlexFailure(13) }
    return o.bytes[pos] == 0 ? 0 : 1
  }
}

private func locate<S: Sequence>(_ n: Node, _ bytes: S) throws -> Int where S.Element == UInt8 {
  var lo = 0
  var hi = n.count
  var budget = n.owner.limits.work
  while lo < hi {
    let mid = (lo + hi) / 2
    let slot = n.keys + mid * n.keyWidth
    let at = slot - Int(u(n.owner, slot, n.keyWidth))
    let cmp = try compare(n.owner, at, bytes, &budget)
    if cmp == 0 { return mid }
    if cmp < 0 { lo = mid + 1 } else { hi = mid }
  }
  return -1
}

private func locate(_ n: Node, _ key: String) throws -> Int {
  try validate(key, key: true, maxBytes: n.owner.limits.bytes)
  if let result = try key.utf8.withContiguousStorageIfAvailable({ try locate(n, $0) }) {
    return result
  }
  return try locate(n, key.utf8)
}

private func locate(_ n: Node, _ key: FlexKey) throws -> Int { try locate(n, key.bytes) }

private func find(_ n: Node, _ key: String) throws -> Int {
  let at = try locate(n, key)
  if at < 0 { throw FlexFailure(23) }
  return at
}

private func find(_ n: Node, _ key: FlexKey) throws -> Int {
  let at = try locate(n, key)
  if at < 0 { throw FlexFailure(23) }
  return at
}

public struct FlexString: Sendable {
  fileprivate let n: Node

  public var length: Int { n.count }

  public var isEmpty: Bool { length == 0 }

  public func toString() -> String {
    withExtendedLifetime(n.owner) {
      String(
        decoding: UnsafeBufferPointer(start: n.owner.bytes + n.at, count: n.count), as: UTF8.self)
    }
  }

  public func toBytes() -> [UInt8] {
    withExtendedLifetime(n.owner) {
      Array(UnsafeBufferPointer(start: n.owner.bytes + n.at, count: n.count))
    }
  }
}

public struct FlexBytes: Sendable {
  fileprivate let n: Node

  public var length: Int { n.count }

  public var isEmpty: Bool { length == 0 }

  public func get(_ i: Int) throws -> UInt8 {
    _ = try index(n, i)
    return UInt8(u(n.owner, n.at + i, 1))
  }

  public func toBytes() -> [UInt8] {
    withExtendedLifetime(n.owner) {
      Array(UnsafeBufferPointer(start: n.owner.bytes + n.at, count: n.count))
    }
  }
}

public struct FlexInt64List: Sendable {
  fileprivate let n: Node

  public var length: Int { n.count }

  public var isEmpty: Bool { length == 0 }

  public func get(_ i: Int) throws -> Int64 { try intAt(n, i) }

  public func toList() throws -> [Int64] { try (0..<length).map(get) }
}

public struct FlexFloat64List: Sendable {
  fileprivate let n: Node

  public var length: Int { n.count }

  public var isEmpty: Bool { length == 0 }

  public func get(_ i: Int) throws -> Double { try floatAt(n, i) }

  public func toList() throws -> [Double] { try (0..<length).map(get) }
}

public struct FlexMap: Sendable {
  fileprivate let n: Node

  public var length: Int { n.count }

  public var isEmpty: Bool { length == 0 }

  public func typeOf(_ key: String) throws -> FlexType {
    FlexType(rawValue: try kind(packed(n, try find(n, key)) >> 2))!
  }

  public func isNull(_ key: String) throws -> Bool { try typeOf(key) == .nullValue }

  public func getInt64(_ key: String) throws -> Int64 { try intAt(n, try find(n, key)) }

  public func getFloat64(_ key: String) throws -> Double { try floatAt(n, try find(n, key)) }

  public func getBool(_ key: String) throws -> Bool { try boolAt(n, try find(n, key)) }

  public func getMap(_ key: String) throws -> FlexMap {
    FlexMap(n: try typed(n, try find(n, key), 6))
  }

  public func getList(_ key: String) throws -> FlexList {
    FlexList(n: try typed(n, try find(n, key), 7))
  }

  public func getString(_ key: String) throws -> FlexString {
    FlexString(n: try typed(n, try find(n, key), 4))
  }

  public func getBytes(_ key: String) throws -> FlexBytes {
    FlexBytes(n: try typed(n, try find(n, key), 5))
  }

  public func getInt64List(_ key: String) throws -> FlexInt64List {
    FlexInt64List(n: try typed(n, try find(n, key), 8))
  }

  public func getFloat64List(_ key: String) throws -> FlexFloat64List {
    FlexFloat64List(n: try typed(n, try find(n, key), 9))
  }

  public func containsKey(_ key: String) throws -> Bool { try locate(n, key) >= 0 }

  public func getInt64Or(_ key: String, _ fallback: Int64) throws -> Int64 {
    let at = try locate(n, key)
    return try at < 0 ? fallback : intAt(n, at)
  }

  public func typeOf(_ key: FlexKey) throws -> FlexType {
    FlexType(rawValue: try kind(packed(n, try find(n, key)) >> 2))!
  }

  public func isNull(_ key: FlexKey) throws -> Bool { try typeOf(key) == .nullValue }

  public func getInt64(_ key: FlexKey) throws -> Int64 { try intAt(n, try find(n, key)) }

  public func getFloat64(_ key: FlexKey) throws -> Double { try floatAt(n, try find(n, key)) }

  public func getBool(_ key: FlexKey) throws -> Bool { try boolAt(n, try find(n, key)) }

  public func getMap(_ key: FlexKey) throws -> FlexMap {
    FlexMap(n: try typed(n, try find(n, key), 6))
  }

  public func getList(_ key: FlexKey) throws -> FlexList {
    FlexList(n: try typed(n, try find(n, key), 7))
  }

  public func getString(_ key: FlexKey) throws -> FlexString {
    FlexString(n: try typed(n, try find(n, key), 4))
  }

  public func getBytes(_ key: FlexKey) throws -> FlexBytes {
    FlexBytes(n: try typed(n, try find(n, key), 5))
  }

  public func getInt64List(_ key: FlexKey) throws -> FlexInt64List {
    FlexInt64List(n: try typed(n, try find(n, key), 8))
  }

  public func getFloat64List(_ key: FlexKey) throws -> FlexFloat64List {
    FlexFloat64List(n: try typed(n, try find(n, key), 9))
  }

  public func containsKey(_ key: FlexKey) throws -> Bool { try locate(n, key) >= 0 }

  public func getInt64Or(_ key: FlexKey, _ fallback: Int64) throws -> Int64 {
    let at = try locate(n, key)
    return try at < 0 ? fallback : intAt(n, at)
  }

  /// Position in this Map's UTF-8 key order; -1 if absent.
  public func indexOf(_ key: String) throws -> Int { try locate(n, key) }

  public func indexOf(_ key: FlexKey) throws -> Int { try locate(n, key) }

  public func typeAt(_ at: Int) throws -> FlexType {
    FlexType(rawValue: try kind(packed(n, try index(n, at)) >> 2))!
  }

  public func isNullAt(_ at: Int) throws -> Bool { try typeAt(at) == .nullValue }

  public func getInt64At(_ at: Int) throws -> Int64 { try intAt(n, try index(n, at)) }

  public func getFloat64At(_ at: Int) throws -> Double { try floatAt(n, try index(n, at)) }

  public func getBoolAt(_ at: Int) throws -> Bool { try boolAt(n, try index(n, at)) }

  public func getMapAt(_ at: Int) throws -> FlexMap {
    FlexMap(n: try typed(n, try index(n, at), 6))
  }

  public func getListAt(_ at: Int) throws -> FlexList {
    FlexList(n: try typed(n, try index(n, at), 7))
  }

  public func getStringAt(_ at: Int) throws -> FlexString {
    FlexString(n: try typed(n, try index(n, at), 4))
  }

  public func getBytesAt(_ at: Int) throws -> FlexBytes {
    FlexBytes(n: try typed(n, try index(n, at), 5))
  }

  public func getInt64ListAt(_ at: Int) throws -> FlexInt64List {
    FlexInt64List(n: try typed(n, try index(n, at), 8))
  }

  public func getFloat64ListAt(_ at: Int) throws -> FlexFloat64List {
    FlexFloat64List(n: try typed(n, try index(n, at), 9))
  }

  public func keyAt(_ i: Int) throws -> FlexString {
    _ = try index(n, i)
    let slot = n.keys + i * n.keyWidth
    let at = slot - Int(u(n.owner, slot, n.keyWidth))
    var end = at
    while u(n.owner, end, 1) != 0 { end += 1 }
    return FlexString(n: Node(n.owner, at, 1, end - at, 4))
  }

  public var keys: AnySequence<FlexString> {
    AnySequence((0..<length).lazy.map { try! self.keyAt($0) })
  }

  public func toBytes() throws -> [UInt8] {
    let r = try root(n.owner)
    if r.at == n.at && r.kind == n.kind {
      return withExtendedLifetime(n.owner) {
        Array(UnsafeBufferPointer(start: n.owner.bytes, count: n.owner.count))
      }
    }
    let copy = try Flex().build(n.kind) { try copyNode(n, $0) }
    return withExtendedLifetime(copy.owner) {
      Array(UnsafeBufferPointer(start: copy.owner.bytes, count: copy.owner.count))
    }
  }
}

public struct FlexList: Sendable {
  fileprivate let n: Node

  public var length: Int { n.count }

  public var isEmpty: Bool { length == 0 }

  public func typeOf(_ key: Int) throws -> FlexType {
    FlexType(rawValue: try kind(packed(n, try index(n, key)) >> 2))!
  }

  public func isNull(_ key: Int) throws -> Bool { try typeOf(key) == .nullValue }

  public func getInt64(_ key: Int) throws -> Int64 { try intAt(n, try index(n, key)) }

  public func getFloat64(_ key: Int) throws -> Double { try floatAt(n, try index(n, key)) }

  public func getBool(_ key: Int) throws -> Bool { try boolAt(n, try index(n, key)) }

  public func getMap(_ key: Int) throws -> FlexMap {
    FlexMap(n: try typed(n, try index(n, key), 6))
  }

  public func getList(_ key: Int) throws -> FlexList {
    FlexList(n: try typed(n, try index(n, key), 7))
  }

  public func getString(_ key: Int) throws -> FlexString {
    FlexString(n: try typed(n, try index(n, key), 4))
  }

  public func getBytes(_ key: Int) throws -> FlexBytes {
    FlexBytes(n: try typed(n, try index(n, key), 5))
  }

  public func getInt64List(_ key: Int) throws -> FlexInt64List {
    FlexInt64List(n: try typed(n, try index(n, key), 8))
  }

  public func getFloat64List(_ key: Int) throws -> FlexFloat64List {
    FlexFloat64List(n: try typed(n, try index(n, key), 9))
  }

  public func toBytes() throws -> [UInt8] {
    let r = try root(n.owner)
    if r.at == n.at && r.kind == n.kind {
      return withExtendedLifetime(n.owner) {
        Array(UnsafeBufferPointer(start: n.owner.bytes, count: n.owner.count))
      }
    }
    let copy = try Flex().build(n.kind) { try copyNode(n, $0) }
    return withExtendedLifetime(copy.owner) {
      Array(UnsafeBufferPointer(start: copy.owner.bytes, count: copy.owner.count))
    }
  }
}

private final class Session { var error: Error? }

// Language-local FlexBuffers layout. Only offsets survive a reserve call.
private func uw(_ x: Int) -> Int { x <= 255 ? 1 : x <= 65535 ? 2 : x <= 0xffff_ffff ? 4 : 8 }

private func iw(_ x: Int64) -> Int {
  x >= -128 && x <= 127
    ? 1 : x >= -32768 && x <= 32767 ? 2 : x >= -2_147_483_648 && x <= 2_147_483_647 ? 4 : 8
}

private func fw(_ x: Double) -> Int {
  !x.isNaN && Double(Float(x)).bitPattern == x.bitPattern ? 4 : 8
}

private struct WV {
  let type: Int, bits: UInt64, width: Int

  init(_ type: Int, _ bits: UInt64, _ width: Int) {
    self.type = type
    self.bits = bits
    self.width = width
  }

  var reference: Bool { ![0, 1, 2, 3, 26].contains(type) }

  func fits(_ slot: Int, _ w: Int) -> Bool {
    reference ? slot >= Int(bits) && uw(slot - Int(bits)) <= w : width <= w
  }

  func packed(_ w: Int) -> UInt64 {
    UInt64((type << 2) | (reference ? width : w).trailingZeroBitCount)
  }
}

private struct WK { let at: Int, count: Int }

// Swift String equality normalizes; dictionary equality here must be byte exact.
private struct UTF8Key: Hashable {
  let text: String

  static func == (a: Self, b: Self) -> Bool { a.text.utf8.elementsEqual(b.text.utf8) }

  func hash(into hasher: inout Hasher) { for b in text.utf8 { hasher.combine(b) } }
}

private struct WE {
  let key: WK?
  let value: WV
}

private final class WF {
  let type: Int
  var entries: [WE] = []
  var keys = Set<UTF8Key>()

  init(_ kind: Int) { type = kind == 6 ? 9 : 10 }
}

private final class Writer {
  let session = Session(), thread = pthread_self()
  var info = FlexWriteBuffer(), token: UInt64 = 0
  var pointer: UnsafeMutableRawPointer?
  let limits = ResourceLimits()
  var size = 0, metadata = 0, work = 0
  var frames: [WF] = [], keys: [UTF8Key: WK] = [:]

  init(_ identity: [UInt8], _ kind: Int, _ initialCapacity: Int) throws {
    guard initialCapacity > 0 else { throw FlexFailure(20) }
    guard initialCapacity <= limits.bytes else { throw FlexFailure(13) }
    work = limits.work
    try identity.withUnsafeBufferPointer {
      try check(
        flex_writer_begin(
          FLEX_ABI_VERSION, $0.baseAddress, UInt32(kind), nil, UInt64(initialCapacity), &info))
    }
    token = info.token
    pointer = UnsafeMutableRawPointer(info.bytes!)
  }

  deinit { close() }

  func close() {
    pointer = nil
    for f in frames {
      f.entries.removeAll()
      f.keys.removeAll()
    }
    frames.removeAll()
    keys.removeAll()
    if token != 0 { _ = flex_writer_abort(token) }
    token = 0
  }

  func charge(_ n: Int) throws {
    work -= n
    if work < 0 { throw FlexFailure(13) }
  }

  func reserve(_ end: Int, _ meta: Int) throws {
    guard end <= limits.bytes && meta <= limits.metadata else { throw FlexFailure(13) }
    if end <= Int(info.capacity) && meta <= Int(info.metadata) { return }
    pointer = nil
    let requested =
      meta > Int(info.metadata)
      ? min(
        limits.metadata,
        max(limits.initialMetadata, meta <= limits.metadata / 2 ? meta * 2 : limits.metadata))
      : Int(info.metadata)
    try check(flex_writer_reserve(token, UInt64(end), UInt64(requested), &info))
    pointer = UnsafeMutableRawPointer(info.bytes!)
  }

  func account(_ n: Int) throws {
    metadata += n
    try reserve(size, metadata)
  }

  func room(_ n: Int) throws {
    try charge(n)
    try reserve(size + n, metadata)
  }

  func raw(_ bits: UInt64, _ w: Int) throws {
    try room(w)
    switch w {
    case 1:
      pointer!.storeBytes(of: UInt8(truncatingIfNeeded: bits), toByteOffset: size, as: UInt8.self)
    case 2:
      pointer!.storeBytes(
        of: UInt16(truncatingIfNeeded: bits).littleEndian, toByteOffset: size, as: UInt16.self)
    case 4:
      pointer!.storeBytes(
        of: UInt32(truncatingIfNeeded: bits).littleEndian, toByteOffset: size, as: UInt32.self)
    default: pointer!.storeBytes(of: bits.littleEndian, toByteOffset: size, as: UInt64.self)
    }
    size += w
  }

  func align(_ w: Int) throws {
    let n = (-size) & (w - 1)
    try room(n)
    pointer!.advanced(by: size).initializeMemory(as: UInt8.self, repeating: 0, count: n)
    size += n
  }

  func value(_ v: WV, _ w: Int) throws {
    if v.reference {
      try raw(UInt64(size) - v.bits, w)
    } else if v.type == 3 && w == 4 {
      try raw(UInt64(Float(Double(bitPattern: v.bits)).bitPattern), w)
    } else {
      try raw(v.bits, w)
    }
  }

  func start(_ kind: Int) throws -> WF {
    guard frames.count < limits.depth else { throw FlexFailure(13) }
    try account(256)
    let f = WF(kind)
    frames.append(f)
    return f
  }

  func prepare(_ frame: WF, _ key: String?) throws -> WK? {
    guard frames.last === frame else { throw FlexFailure(28) }
    guard frame.entries.count < limits.elements else { throw FlexFailure(13) }
    try account(256)
    guard let key = key else { return nil }
    try validate(key, key: true, maxBytes: limits.bytes)
    let lookup = UTF8Key(text: key)
    guard frame.keys.insert(lookup).inserted else { throw FlexFailure(26) }
    if let k = keys[lookup] { return k }
    let count = key.utf8.count
    try account(count + 64)
    let k = WK(at: size, count: count)
    try textBytes(key)
    try raw(0, 1)
    keys[lookup] = k
    return k
  }

  func textBytes(_ s: String) throws {
    let n = s.utf8.count
    try room(n)
    let start = size
    let copied: Void? = s.utf8.withContiguousStorageIfAvailable { b in
      if n > 0 { pointer!.advanced(by: start).copyMemory(from: b.baseAddress!, byteCount: n) }
    }
    if copied == nil {
      for b in s.utf8 {
        pointer!.storeBytes(of: b, toByteOffset: size, as: UInt8.self)
        size += 1
      }
      return
    }
    size += n
  }

  func text(_ s: String) throws -> WV {
    try validate(s, maxBytes: limits.bytes)
    let w = uw(s.utf8.count)
    try align(w)
    try raw(UInt64(s.utf8.count), w)
    let at = size
    try textBytes(s)
    try raw(0, 1)
    return WV(5, UInt64(at), w)
  }

  func blob(_ b: [UInt8], _ string: Bool = false) throws -> WV {
    guard b.count <= limits.bytes else { throw FlexFailure(13) }
    let w = uw(b.count)
    try align(w)
    try raw(UInt64(b.count), w)
    let at = size
    try room(b.count)
    b.withUnsafeBytes {
      if b.count > 0 {
        pointer!.advanced(by: size).copyMemory(from: $0.baseAddress!, byteCount: b.count)
      }
    }
    size += b.count
    if string { try raw(0, 1) }
    return WV(string ? 5 : 25, UInt64(at), w)
  }

  func ints(_ xs: [Int64]) throws -> WV {
    guard xs.count <= limits.elements else { throw FlexFailure(13) }
    try charge(xs.count * 4)
    var w = uw(xs.count)
    for x in xs { w = max(w, iw(x)) }
    try align(w)
    try raw(UInt64(xs.count), w)
    let at = size
    try room(xs.count * w)
    if w == 8 {
      xs.withUnsafeBytes {
        if !$0.isEmpty {
          pointer!.advanced(by: size).copyMemory(from: $0.baseAddress!, byteCount: $0.count)
        }
      }
      size += xs.count * w
    } else {
      for x in xs {
        switch w {
        case 1:
          pointer!.storeBytes(of: Int8(truncatingIfNeeded: x), toByteOffset: size, as: Int8.self)
        case 2:
          pointer!.storeBytes(
            of: Int16(truncatingIfNeeded: x).littleEndian, toByteOffset: size, as: Int16.self)
        default:
          pointer!.storeBytes(
            of: Int32(truncatingIfNeeded: x).littleEndian, toByteOffset: size, as: Int32.self)
        }
        size += w
      }
    }
    return WV(11, UInt64(at), w)
  }

  func floats(_ xs: [Double]) throws -> WV {
    guard xs.count <= limits.elements else { throw FlexFailure(13) }
    try charge(xs.count * 4)
    var w = max(4, uw(xs.count))
    for x in xs { w = max(w, fw(x)) }
    try align(w)
    try raw(UInt64(xs.count), w)
    let at = size
    try room(xs.count * w)
    if w == 8 {
      xs.withUnsafeBytes {
        if !$0.isEmpty {
          pointer!.advanced(by: size).copyMemory(from: $0.baseAddress!, byteCount: $0.count)
        }
      }
      size += xs.count * w
    } else {
      for x in xs {
        pointer!.storeBytes(of: Float(x), toByteOffset: size, as: Float.self)
        size += 4
      }
    }
    return WV(13, UInt64(at), w)
  }

  func vector(_ values: [WV], _ type: Int, _ keys: WV? = nil) throws -> WV {
    try charge(values.count * 4)
    let prefix = keys == nil ? 1 : 3
    var width = 0
    for w in [1, 2, 4, 8] {
      let start = size + ((-size) & (w - 1))
      if uw(values.count) > w || (keys != nil && !keys!.fits(start, w)) { continue }
      if values.enumerated().allSatisfy({ $0.element.fits(start + (prefix + $0.offset) * w, w) }) {
        width = w
        break
      }
    }
    guard width > 0 else { throw FlexFailure(13) }
    try align(width)
    if let keys = keys {
      try value(keys, width)
      try raw(UInt64(keys.width), width)
    }
    try raw(UInt64(values.count), width)
    let at = size
    for v in values { try value(v, width) }
    if type == 9 || type == 10 { for v in values { try raw(v.packed(width), 1) } }
    return WV(type, UInt64(at), width)
  }

  func less(_ a: WE, _ b: WE) throws -> Bool {
    let x = a.key!
    let y = b.key!
    for i in 0..<min(x.count, y.count) {
      try charge(1)
      let l = pointer!.load(fromByteOffset: x.at + i, as: UInt8.self)
      let r = pointer!.load(fromByteOffset: y.at + i, as: UInt8.self)
      if l != r { return l < r }
    }
    try charge(1)
    return x.count < y.count
  }

  func finish(_ f: WF) throws -> WV {
    guard frames.last === f else { throw FlexFailure(28) }
    var keyVector: WV?
    if f.type == 9 {
      try f.entries.sort(by: less)
      keyVector = try vector(f.entries.map { WV(4, UInt64($0.key!.at), 1) }, 14)
    }
    let v = try vector(f.entries.map { $0.value }, f.type, keyVector)
    frames.removeLast()
    f.entries.removeAll()
    f.keys.removeAll()
    return v
  }

  func commit(_ f: WF) throws -> UInt64 {
    let v = try finish(f)
    var w = 1
    while !v.fits(size + ((-size) & (w - 1)), w) {
      w *= 2
      guard w <= 8 else { throw FlexFailure(13) }
    }
    try align(w)
    try value(v, w)
    try raw(v.packed(w), 1)
    try raw(UInt64(w), 1)
    pointer = nil
    var handle: UInt64 = 0
    let code = flex_writer_commit(token, UInt64(size), &handle)
    token = 0
    try check(code)
    return handle
  }
}

public final class Flex: @unchecked Sendable {
  public var runtime: FlexRuntime { get throws { try FlexRuntime() } }

  let rpcLock = NSLock()
  var rpcTask: Task<RpcClient, any Error>?
  var rpcClosed = false
  private var rpcGeneration = 0

  func rpcClient() async throws -> RpcClient {
    let (task, generation) = try rpcLock.withLock { () -> (Task<RpcClient, any Error>, Int) in
      if rpcClosed { throw FlexRpcFailure(34) }
      if let task = rpcTask { return (task, rpcGeneration) }
      rpcGeneration += 1
      let task = Task { try await RpcClient(BootstrapBinding().openContext("swift.rpc")) }
      rpcTask = task
      return (task, rpcGeneration)
    }
    do { return try await task.value } catch {
      rpcLock.withLock { if rpcGeneration == generation { rpcTask = nil } }
      if let error = error as? BootstrapFailure { throw FlexRpcFailure(error.code) }
      throw error
    }
  }

  private let instance: [UInt8]

  public init() throws {
    guard flex_runtime_abi_version() == 1 else { throw FlexFailure(19) }
    var id = [UInt8](repeating: 0, count: 16)
    try check(flex_runtime_info(&id))
    instance = id
  }

  fileprivate func build(
    _ kind: Int, initialCapacity: Int = 256, _ fill: @escaping (Builder) throws -> Void
  ) throws -> Node {
    let writer = try Writer(instance, kind, initialCapacity)
    defer { writer.close() }
    let frame = try writer.start(kind)
    let b = kind == 6 ? FlexMapBuilder(writer, frame) : FlexListBuilder(writer, frame)
    defer { b.active = false }
    try fill(b)
    if let error = writer.session.error { throw error }
    b.active = false
    return try root(Owner(writer.commit(frame)))
  }

  /// Initial encoded byte capacity, including nested containers; positive and subject to runtime quotas.
  /// Automatically grows if needed.
  public func buildMap(
    initialCapacity: Int = 256, _ fill: @escaping (FlexMapBuilder) throws -> Void
  ) throws -> FlexMap {
    FlexMap(n: try build(6, initialCapacity: initialCapacity) { try fill($0 as! FlexMapBuilder) })
  }

  /// Same reservation semantics as buildMap.
  public func buildList(
    initialCapacity: Int = 256, _ fill: @escaping (FlexListBuilder) throws -> Void
  ) throws -> FlexList {
    FlexList(n: try build(7, initialCapacity: initialCapacity) { try fill($0 as! FlexListBuilder) })
  }

  private func read(_ bytes: [UInt8], _ kind: UInt32) throws -> Node {
    guard bytes.count <= ResourceLimits().bytes else { throw FlexFailure(13) }
    var handle: UInt64 = 0
    let code = instance.withUnsafeBufferPointer { id in
      bytes.withUnsafeBufferPointer { input in
        flex_data_import(
          1, id.baseAddress, input.baseAddress, UInt64(input.count), nil, kind, &handle)
      }
    }
    try check(code)
    return try root(Owner(handle))
  }

  public func readMap(_ bytes: [UInt8]) throws -> FlexMap { FlexMap(n: try read(bytes, 6)) }

  public func readList(_ bytes: [UInt8]) throws -> FlexList { FlexList(n: try read(bytes, 7)) }
}

public class Builder {
  fileprivate let writer: Writer, frame: WF
  fileprivate var active = true

  fileprivate init(_ writer: Writer, _ frame: WF) {
    self.writer = writer
    self.frame = frame
  }

  fileprivate func edit(_ key: String?, _ f: () throws -> WV) throws {
    guard writer.thread == pthread_self() else { throw FlexFailure(27) }
    guard active else { throw FlexFailure(27) }
    if let error = writer.session.error { throw error }
    do {
      let k = try writer.prepare(frame, key)
      frame.entries.append(WE(key: k, value: try f()))
    } catch {
      if writer.session.error == nil { writer.session.error = error }
      throw error
    }
  }

  fileprivate func nested(_ key: String?, _ kind: Int, _ fill: @escaping (Builder) throws -> Void)
    throws
  {
    try edit(key) {
      let frame = try writer.start(kind)
      let b = kind == 6 ? FlexMapBuilder(writer, frame) : FlexListBuilder(writer, frame)
      defer { b.active = false }
      try fill(b)
      if let error = writer.session.error { throw error }
      return try writer.finish(frame)
    }
  }
}

public final class FlexMapBuilder: Builder {
  public func putNull(_ key: String) throws { try edit(key) { WV(0, 0, 1) } }

  public func putBool(_ key: String, _ value: Bool) throws {
    try edit(key) { WV(26, value ? 1 : 0, 1) }
  }

  public func putInt64(_ key: String, _ value: Int64) throws {
    try edit(key) { WV(1, UInt64(bitPattern: value), iw(value)) }
  }

  public func putFloat64(_ key: String, _ value: Double) throws {
    try edit(key) { WV(3, value.bitPattern, fw(value)) }
  }

  public func putString(_ key: String, _ value: String) throws {
    try edit(key) { try writer.text(value) }
  }

  public func putBytes(_ key: String, _ value: [UInt8]) throws {
    try edit(key) { try writer.blob(value) }
  }

  public func putInt64List(_ key: String, _ value: [Int64]) throws {
    try edit(key) { try writer.ints(value) }
  }

  public func putFloat64List(_ key: String, _ value: [Double]) throws {
    try edit(key) { try writer.floats(value) }
  }

  public func putMap(_ key: String, _ fill: @escaping (FlexMapBuilder) throws -> Void) throws {
    try nested(key, 6) { try fill($0 as! FlexMapBuilder) }
  }

  public func putList(_ key: String, _ fill: @escaping (FlexListBuilder) throws -> Void) throws {
    try nested(key, 7) { try fill($0 as! FlexListBuilder) }
  }
}

public final class FlexListBuilder: Builder {
  public func addNull() throws { try edit(nil) { WV(0, 0, 1) } }

  public func addBool(_ value: Bool) throws { try edit(nil) { WV(26, value ? 1 : 0, 1) } }

  public func addInt64(_ value: Int64) throws {
    try edit(nil) { WV(1, UInt64(bitPattern: value), iw(value)) }
  }

  public func addFloat64(_ value: Double) throws {
    try edit(nil) { WV(3, value.bitPattern, fw(value)) }
  }

  public func addString(_ value: String) throws { try edit(nil) { try writer.text(value) } }

  public func addBytes(_ value: [UInt8]) throws { try edit(nil) { try writer.blob(value) } }

  public func addInt64List(_ value: [Int64]) throws { try edit(nil) { try writer.ints(value) } }

  public func addFloat64List(_ value: [Double]) throws {
    try edit(nil) { try writer.floats(value) }
  }

  public func addMap(_ fill: @escaping (FlexMapBuilder) throws -> Void) throws {
    try nested(nil, 6) { try fill($0 as! FlexMapBuilder) }
  }

  public func addList(_ fill: @escaping (FlexListBuilder) throws -> Void) throws {
    try nested(nil, 7) { try fill($0 as! FlexListBuilder) }
  }
}

private func copyNode(_ n: Node, _ b: Builder) throws {
  for i in 0..<n.count {
    let key = try n.kind == 6 ? FlexMap(n: n).keyAt(i).toString() : nil
    let c = try child(n, i)
    switch c.kind {
    case 0: try b.edit(key) { WV(0, 0, 1) }
    case 1:
      let v = try boolAt(n, i)
      try b.edit(key) { WV(26, v ? 1 : 0, 1) }
    case 2:
      let v = try intAt(n, i)
      try b.edit(key) { WV(1, UInt64(bitPattern: v), iw(v)) }
    case 3:
      let v = try floatAt(n, i)
      try b.edit(key) { WV(3, v.bitPattern, fw(v)) }
    case 4: try b.edit(key) { try b.writer.blob(FlexString(n: c).toBytes(), true) }
    case 5: try b.edit(key) { try b.writer.blob(FlexBytes(n: c).toBytes()) }
    case 6, 7: try b.nested(key, c.kind) { try copyNode(c, $0) }
    case 8: try b.edit(key) { try b.writer.ints(FlexInt64List(n: c).toList()) }
    default: try b.edit(key) { try b.writer.floats(FlexFloat64List(n: c).toList()) }
    }
  }
}

// Binding-only conversion. The root path retains its owner without encoding.
extension FlexMap {
  static func rpcAdopt(_ token: UInt64) throws -> FlexMap { FlexMap(n: try root(Owner(token))) }

  func rpcBorrow<T>(_ body: (UInt64) throws -> T) throws -> T {
    let r = try root(n.owner)
    if r.at == n.at && r.kind == n.kind {
      return try withExtendedLifetime(n.owner) { try body(n.owner.handle) }
    }
    let value = try Flex().readMap(toBytes())
    return try withExtendedLifetime(value) { try body(value.n.owner.handle) }
  }
}
