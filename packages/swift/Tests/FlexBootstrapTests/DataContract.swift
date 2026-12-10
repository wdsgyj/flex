import Foundation

#if canImport(FlexBootstrap)
  import FlexBootstrap
#endif

// Shared between SPM tests and both Apple acceptance hosts.
enum DataContract {
  static func require(_ yes: Bool) throws {
    if !yes { throw NSError(domain: "Flex data contract", code: 1) }
  }
  static func fails(_ code: UInt32, _ body: () throws -> Void) throws {
    do { try body() } catch let e as FlexFailure {
      try require(e.code == code)
      return
    }
    throw NSError(domain: "Expected FlexFailure", code: Int(code))
  }
  static func run(_ load: (String) throws -> Data) throws {
    let flex = try Flex()
    let absent = try flex.buildMap { _ in }
    try require(absent.indexOf("") == -1)
    let scalar = try flex.buildMap { m in
      try m.putNull("null")
      try m.putInt64("i", 42)
      try m.putFloat64("f", 1.5)
    }
    for target in [absent, scalar] {
      for index in [-1, target.length, Int.max] {
        try fails(24) { _ = try target.typeAt(index) }
        try fails(24) { _ = try target.isNullAt(index) }
        try fails(24) { _ = try target.getInt64At(index) }
        try fails(24) { _ = try target.getFloat64At(index) }
        try fails(24) { _ = try target.getBoolAt(index) }
        try fails(24) { _ = try target.getMapAt(index) }
        try fails(24) { _ = try target.getListAt(index) }
        try fails(24) { _ = try target.getStringAt(index) }
        try fails(24) { _ = try target.getBytesAt(index) }
        try fails(24) { _ = try target.getInt64ListAt(index) }
        try fails(24) { _ = try target.getFloat64ListAt(index) }
      }
    }
    let nullIndex = try scalar.indexOf("null")
    try require(scalar.isNullAt(nullIndex))
    try fails(22) { _ = try scalar.getInt64At(nullIndex) }
    try fails(22) { _ = try scalar.getFloat64At(nullIndex) }
    try fails(22) { _ = try scalar.getBoolAt(nullIndex) }
    try fails(22) { _ = try scalar.getMapAt(nullIndex) }
    try fails(22) { _ = try scalar.getListAt(nullIndex) }
    try fails(22) { _ = try scalar.getStringAt(nullIndex) }
    try fails(22) { _ = try scalar.getBytesAt(nullIndex) }
    try fails(22) { _ = try scalar.getInt64ListAt(nullIndex) }
    try fails(22) { _ = try scalar.getFloat64ListAt(nullIndex) }
    try require(!scalar.isNullAt(scalar.indexOf("i")))
    try fails(22) { _ = try scalar.getFloat64At(scalar.indexOf("i")) }
    try fails(22) { _ = try scalar.getInt64At(scalar.indexOf("f")) }
    try fails(25) { _ = try scalar.indexOf("bad\0key") }
    let query = try JSONSerialization.jsonObject(with: load("queries.json")) as! [String: Any]
    let keys = query["keys"] as! [String]
    let map = try flex.buildMap { m in
      for (i, k) in keys.enumerated() { try m.putInt64(k, Int64(i)) }
    }
    for q in query["queries"] as! [[String: Any]] {
      let k = q["key"] as! String
      if let code = q["error"] as? NSNumber {
        try fails(code.uint32Value) { _ = try map.getInt64(k) }
        try fails(code.uint32Value) { _ = try map.getInt64(FlexKey(k)) }
        try require(!map.containsKey(k))
        try require(map.indexOf(k) == -1 && map.indexOf(FlexKey(k)) == -1)
      } else {
        let v = (q["value"] as! NSNumber).int64Value
        try require(map.getInt64(k) == v)
        try require(map.getInt64(FlexKey(k)) == v)
      }
    }
    for codes in query["invalid_utf16"] as! [[UInt16]] {
      // Swift repairs lone surrogates at its String boundary; only inputs
      // that retain the exact UTF16 sequence can be rejected by our API.
      let k = String(decoding: codes, as: UTF16.self)
      if Array(k.utf16) == codes {
        try fails(25) { _ = try map.containsKey(k) }
        try fails(25) { _ = try FlexKey(k) }
      }
    }
    let sorted = keys.sorted { Array($0.utf8).lexicographicallyPrecedes(Array($1.utf8)) }
    for i in sorted.indices {
      try require(Array(map.keyAt(i).toString().utf8) == Array(sorted[i].utf8))
      try require(map.indexOf(sorted[i]) == i && map.indexOf(FlexKey(sorted[i])) == i)
      try require(map.getInt64At(i) == map.getInt64(sorted[i]))
    }
    let cases = try JSONSerialization.jsonObject(with: load("wire/cases.json")) as! [String: Any]
    for c in cases["cases"] as! [[String: Any]] {
      let data = Array(try load("wire/" + (c["file"] as! String)))
      if let code = c["error"] as? NSNumber {
        try fails(code.uint32Value) { _ = try flex.readMap(data) }
      } else {
        let m = try flex.readMap(data)
        let model = c["value"] as! [Any]
        try collection(m, nil, model)
        try collection(flex.readMap(m.toBytes()), nil, model)
      }
    }
    try builders(flex, load("builders.json"))
  }
  static func builders(_ flex: Flex, _ data: Data) throws {
    let cases = try JSONSerialization.jsonObject(with: data) as! [String: Any]
    try require((cases["version"] as! Int) == 1)
    func emit(_ name: String, _ wire: [UInt8]) throws {
      if let output = ProcessInfo.processInfo.environment["FLEX_BUILDER_OUTPUT"] {
        let dir = URL(fileURLWithPath: output, isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        try Data(wire).write(to: dir.appendingPathComponent(name + ".flex"))
      }
    }
    func verify(_ name: String, _ map: FlexMap, _ check: (FlexMap) throws -> Void) throws {
      try check(map)
      let wire = try map.toBytes()
      try check(flex.readMap(wire))
      try emit(name, wire)
    }
    func checkRootList(_ l: FlexList) throws {
      try require(l.length == 8 && l.getString(0).toString() == "head")
      try require(l.getList(1).isEmpty && l.getMap(2).isEmpty)
      try require(l.getInt64List(3).toList() == [-128, 32768])
      try require(l.getFloat64List(4).isEmpty)
      try require(l.getBytes(5).toBytes() == [0, 255])
      try require(l.getMap(6).getString("name").toString() == "tail")
      try require(l.getString(7).toString() == "尾")
    }
    let rootList = try flex.buildList { l in
      try l.addString("head")
      try l.addList { _ in }
      try l.addMap { _ in }
      try l.addInt64List([-128, 32768])
      try l.addFloat64List([])
      try l.addBytes([0, 255])
      try l.addMap { try $0.putString("name", "tail") }
      try l.addString("尾")
    }
    try checkRootList(rootList)
    let listWire = try rootList.toBytes()
    try checkRootList(flex.readList(listWire))
    try emit("root-list", listWire)
    let keys = cases["keys"] as! [String]
    let sorted = keys.indices.sorted { keys[$0].utf8.lexicographicallyPrecedes(keys[$1].utf8) }
    let orders = [
      sorted, Array(sorted.reversed()),
      [0, 1].flatMap { parity in Array(stride(from: parity, to: keys.count, by: 2)) },
    ]
    for (order, indices) in orders.enumerated() {
      let map = try flex.buildMap { m in
        for i in indices { try m.putInt64(keys[i], Int64(i)) }
      }
      try verify("keys-\(order)", map) { m in
        try require(m.length == keys.count)
        for i in keys.indices {
          try require(m.getInt64(keys[i]) == Int64(i))
          try require(m.getInt64(FlexKey(keys[i])) == Int64(i))
          try require(Array(m.keyAt(i).toString().utf8) == Array(keys[sorted[i]].utf8))
        }
      }
    }
    for n in cases["payload_lengths"] as! [Int] {
      let bytes = (0..<n).map { UInt8(($0 * 37 + 11) & 255) }
      let text = String(repeating: "é😀", count: n / 6) + String(repeating: "x", count: n % 6)
      let map = try flex.buildMap { m in
        try m.putMap("head") { try $0.putString("name", "先\0é😀") }
        try m.putBytes("payload", bytes)
        try m.putString("text", text)
        try m.putMap("tail") { c in
          try c.putBool("name", true)
          try c.putString("", "尾")
        }
      }
      try verify("growth-\(n)", map) { m in
        try require(m.length == 4)
        try require(m.getMap("head").getString("name").toString() == "先\0é😀")
        try require(m.getBytes("payload").toBytes() == bytes)
        try require(m.getString("text").length == n)
        try require(Array(m.getString("text").toString().utf8) == Array(text.utf8))
        try require(m.getMap("tail").getBool("name"))
        try require(m.getMap("tail").getString("").toString() == "尾")
      }
    }
    for n in cases["list_lengths"] as! [Int] {
      let ints = (0..<n).map { Int64($0 - 128) }
      let floats = (0..<n).map { Double($0) + 0.5 }
      let map = try flex.buildMap { m in
        try m.putList("list") { l in for v in ints { try l.addInt64(v) } }
        try m.putInt64List("ints", ints)
        try m.putFloat64List("floats", floats)
      }
      try verify("list-\(n)", map) { m in
        let l = try m.getList("list")
        try require(l.length == n)
        try require(m.getInt64List("ints").toList() == ints)
        try require(m.getFloat64List("floats").toList() == floats)
        for i in ints.indices { try require(l.getInt64(i) == ints[i]) }
      }
    }
    let integers = (cases["integers"] as! [String]).map { Int64($0)! }
    let doubles = (cases["float_bits"] as! [String]).map {
      Double(bitPattern: UInt64($0, radix: 16)!)
    }
    let numeric = try flex.buildMap { m in
      for (i, v) in integers.enumerated() { try m.putMap("i\(i)") { try $0.putInt64("v", v) } }
      for (i, v) in doubles.enumerated() { try m.putMap("f\(i)") { try $0.putFloat64("v", v) } }
      try m.putInt64List("ints", integers)
      try m.putFloat64List("floats", doubles)
    }
    try verify("numeric", numeric) { m in
      for (i, v) in integers.enumerated() {
        try require(m.getMap("i\(i)").getInt64("v") == v)
        try require(m.getInt64List("ints").get(i) == v)
      }
      for (i, v) in doubles.enumerated() {
        let scalar = try m.getMap("f\(i)").getFloat64("v")
        let typed = try m.getFloat64List("floats").get(i)
        try require(
          v.isNaN
            ? scalar.isNaN && typed.isNaN
            : scalar.bitPattern == v.bitPattern && typed.bitPattern == v.bitPattern)
      }
    }
    let count = cases["record_count"] as! Int
    let records = try flex.buildMap { m in
      try m.putList("records") { l in
        for i in 0..<count {
          try l.addMap { c in
            try c.putInt64("id", Int64(i))
            try c.putString("name", "设置😀")
            try c.putInt64("é", Int64(i))
            try c.putInt64("e\u{301}", Int64(-i - 1))
          }
        }
      }
    }
    try verify("records", records) { m in
      let l = try m.getList("records")
      try require(l.length == count)
      for i in 0..<count {
        let c = try l.getMap(i)
        try require(c.length == 4 && c.getInt64("id") == Int64(i))
        try require(c.getString("name").toString() == "设置😀")
        try require(c.getInt64("é") == Int64(i) && c.getInt64("e\u{301}") == Int64(-i - 1))
      }
    }
    var bytes: [UInt8] = [0, 255]
    var ints: [Int64] = [-128, 32768]
    var floats = [-0.0, 1.5]
    let snapshot = try flex.buildMap { m in
      try m.putBytes("bytes", bytes)
      try m.putInt64List("ints", ints)
      try m.putFloat64List("floats", floats)
      bytes[1] = 7
      ints[0] = 7
      floats[0] = 7
      try m.putList("nested") { l in
        try l.addBytes(bytes)
        try l.addInt64List(ints)
        try l.addFloat64List(floats)
        bytes[1] = 9
        ints[0] = 9
        floats[0] = 9
      }
    }
    try verify("snapshot-0", snapshot) { m in
      try require(m.getBytes("bytes").get(1) == 255)
      try require(m.getInt64List("ints").get(0) == -128)
      try require(m.getFloat64List("floats").get(0).sign == .minus)
      let l = try m.getList("nested")
      try require(l.getBytes(0).get(1) == 7 && l.getInt64List(1).get(0) == 7)
      try require(l.getFloat64List(2).get(0) == 7)
    }
    for (i, model) in (cases["random_models"] as! [[Any]]).enumerated() {
      let wire: [UInt8]
      if model[0] as! String == "m" {
        let m = try flex.buildMap { try emitModel($0, nil, model) }
        try collection(m, nil, model)
        wire = try m.toBytes()
        try collection(flex.readMap(wire), nil, model)
      } else {
        let l = try flex.buildList { try emitModel(nil, $0, model) }
        try collection(nil, l, model)
        wire = try l.toBytes()
        try collection(nil, flex.readList(wire), model)
      }
      try emit("random-\(i)", wire)
    }
    var wideInts: [Int64] = [.min, .max]
    var wideFloats: [Double] = [1e100, -1e100]
    let wide = try flex.buildMap { m in
      try m.putInt64List("ints", wideInts)
      try m.putFloat64List("floats", wideFloats)
      wideInts[0] = 0
      wideInts[1] = 0
      wideFloats[0] = 0
      wideFloats[1] = 0
    }
    try verify("snapshot-wide", wide) { m in
      try require(m.getInt64List("ints").toList() == [.min, .max])
      try require(m.getFloat64List("floats").toList() == [1e100, -1e100])
    }
    var caught = false
    try fails(26) {
      _ = try flex.buildMap { m in
        try m.putInt64("same", 1)
        try m.putMap("child") { try $0.putInt64("same", 2) }
        try fails(26) { try m.putNull("same") }
        caught = true
        try fails(26) { try m.putNull("after") }
      }
    }
    try require(caught)
    final class Sentinel: Error {}
    let sentinel = Sentinel()
    do {
      _ = try flex.buildMap { m in
        do { try m.putList("bad") { _ in throw sentinel } } catch {
          try require((error as? Sentinel) === sentinel)
        }
      }
      throw NSError(domain: "Swallowed nested failure", code: 1)
    } catch { try require((error as? Sentinel) === sentinel) }
    var childBuilder: FlexMapBuilder?
    let stable = try flex.buildMap { m in
      try fails(26) {
        _ = try flex.buildMap { c in
          try c.putNull("x")
          try c.putNull("x")
        }
      }
      try m.putMap("child") { c in
        childBuilder = c
        try c.putString("value", "stable")
      }
    }.getMap("child")
    try fails(27) { try childBuilder!.putNull("late") }
    for i in 0..<20 {
      _ = try flex.buildMap { try $0.putBytes("scratch", [UInt8](repeating: 0, count: 4096 + i)) }
    }
    try require(stable.getString("value").toString() == "stable")
  }
  static func emitModel(_ m: FlexMapBuilder?, _ l: FlexListBuilder?, _ model: [Any]) throws {
    for entry in model[1] as! [Any] {
      let k = m == nil ? "" : (entry as! [Any])[0] as! String
      let v = (m == nil ? entry : (entry as! [Any])[1]) as! [Any]
      switch v[0] as! String {
      case "n": if let m = m { try m.putNull(k) } else { try l!.addNull() }
      case "b":
        if let m = m { try m.putBool(k, v[1] as! Bool) } else { try l!.addBool(v[1] as! Bool) }
      case "i":
        if let m = m {
          try m.putInt64(k, (v[1] as! NSNumber).int64Value)
        } else {
          try l!.addInt64((v[1] as! NSNumber).int64Value)
        }
      case "f":
        if let m = m {
          try m.putFloat64(k, (v[1] as! NSNumber).doubleValue)
        } else {
          try l!.addFloat64((v[1] as! NSNumber).doubleValue)
        }
      case "s":
        if let m = m {
          try m.putString(k, v[1] as! String)
        } else {
          try l!.addString(v[1] as! String)
        }
      case "x":
        if let m = m {
          try m.putBytes(k, v[1] as! [UInt8])
        } else {
          try l!.addBytes(v[1] as! [UInt8])
        }
      case "il":
        if let m = m {
          try m.putInt64List(k, (v[1] as! [NSNumber]).map { $0.int64Value })
        } else {
          try l!.addInt64List((v[1] as! [NSNumber]).map { $0.int64Value })
        }
      case "fl":
        if let m = m {
          try m.putFloat64List(k, (v[1] as! [NSNumber]).map { $0.doubleValue })
        } else {
          try l!.addFloat64List((v[1] as! [NSNumber]).map { $0.doubleValue })
        }
      case "m":
        if let m = m {
          try m.putMap(k) { try emitModel($0, nil, v) }
        } else {
          try l!.addMap { try emitModel($0, nil, v) }
        }
      case "l":
        if let m = m {
          try m.putList(k) { try emitModel(nil, $0, v) }
        } else {
          try l!.addList { try emitModel(nil, $0, v) }
        }
      default: throw NSError(domain: "Model", code: 1)
      }
    }
  }
  static func collection(_ m: FlexMap?, _ l: FlexList?, _ model: [Any]) throws {
    try checkCollection(m, l, model, false)
    try checkCollection(m, l, model, true)
  }

  static func checkCollection(_ m: FlexMap?, _ l: FlexList?, _ model: [Any], _ indexed: Bool) throws
  {
    let values = model[1] as! [Any]
    try require((m?.length ?? l!.length) == values.count)
    for i in values.indices {
      let entry = m == nil ? nil : values[i] as? [Any]
      let k = entry?[0] as? String ?? ""
      let v = (entry?[1] ?? values[i]) as! [Any]
      let at = try m?.indexOf(k) ?? i
      if let m = m {
        try require(at >= 0 && m.indexOf(FlexKey(k)) == at)
        try require(Array(m.keyAt(at).toString().utf8) == Array(k.utf8))
        try require(m.typeAt(at) == m.typeOf(k))
      }
      func isNull() throws -> Bool {
        try m != nil ? (indexed ? m!.isNullAt(at) : m!.isNull(k)) : l!.isNull(i)
      }
      switch v[0] as! String {
      case "n": try require(isNull())
      case "b":
        try require(
          (m != nil ? (indexed ? m!.getBoolAt(at) : m!.getBool(k)) : l!.getBool(i))
            == (v[1] as! Bool))
      case "i":
        try require(
          (m != nil ? (indexed ? m!.getInt64At(at) : m!.getInt64(k)) : l!.getInt64(i))
            == (v[1] as! NSNumber).int64Value)
      case "f":
        try require(
          (m != nil ? (indexed ? m!.getFloat64At(at) : m!.getFloat64(k)) : l!.getFloat64(i))
            == (v[1] as! NSNumber).doubleValue)
      case "s":
        let s = try m != nil ? (indexed ? m!.getStringAt(at) : m!.getString(k)) : l!.getString(i)
        try require(Array(s.toString().utf8) == Array((v[1] as! String).utf8))
      case "x":
        let b = try m != nil ? (indexed ? m!.getBytesAt(at) : m!.getBytes(k)) : l!.getBytes(i)
        try require(b.toBytes() == (v[1] as! [UInt8]))
      case "m":
        try checkCollection(
          m != nil ? (indexed ? m!.getMapAt(at) : m!.getMap(k)) : l!.getMap(i), nil, v, indexed)
      case "l":
        try checkCollection(
          nil, m != nil ? (indexed ? m!.getListAt(at) : m!.getList(k)) : l!.getList(i), v, indexed)
      case "il":
        let a =
          try m != nil ? (indexed ? m!.getInt64ListAt(at) : m!.getInt64List(k)) : l!.getInt64List(i)
        try require(a.toList() == (v[1] as! [NSNumber]).map { $0.int64Value })
      case "fl":
        let a =
          try m != nil
          ? (indexed ? m!.getFloat64ListAt(at) : m!.getFloat64List(k)) : l!.getFloat64List(i)
        try require(a.toList() == (v[1] as! [NSNumber]).map { $0.doubleValue })
      default: throw NSError(domain: "Unknown model", code: 1)
      }
    }
  }
  static func lifetime() throws {
    let flex = try Flex()
    var escaped: FlexMapBuilder?
    let child = try flex.buildMap { m in
      escaped = m
      try m.putMap("child") { try $0.putString("x", "alive") }
    }.getMap("child")
    try require(child.getString("x").toString() == "alive")
    try require(flex.readMap(child.toBytes()).getString("x").toString() == "alive")
    try fails(27) { try escaped!.putNull("late") }
    try fails(26) {
      _ = try flex.buildMap { m in
        try m.putNull("x")
        try? m.putNull("x")
      }
    }
    try fails(28) {
      _ = try flex.buildMap { m in try m.putList("c") { _ in try m.putNull("bad") } }
    }
    try fails(22) { _ = try child.getInt64("x") }
    try fails(23) { _ = try child.getString("absent") }
    try fails(24) { _ = try child.keyAt(-1) }
    final class Result: @unchecked Sendable {
      let lock = NSLock()
      var failed = false
    }
    let result = Result()
    DispatchQueue.concurrentPerform(iterations: 8) { _ in
      for _ in 0..<1000 {
        if (try? child.getString("x").toString()) != "alive" {
          result.lock.lock()
          result.failed = true
          result.lock.unlock()
        }
      }
    }
    try require(!result.failed)
  }
}
