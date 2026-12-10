import Foundation
import XCTest

@testable import FlexBootstrap

final class DataTests: XCTestCase {
  func fails(
    _ code: UInt32, _ body: () throws -> Void, file: StaticString = #filePath, line: UInt = #line
  ) {
    do {
      try body()
      XCTFail("Expected \(code)", file: file, line: line)
    } catch let error as FlexFailure {
      XCTAssertEqual(error.code, code, file: file, line: line)
    } catch { XCTFail("\(error)", file: file, line: line) }
  }

  func testInitialCapacity() throws {
    let flex = try Flex()
    let payload = (0..<8192).map { UInt8($0 & 255) }
    for capacity in [1, 256, 4096, 65536] {
      let map = try flex.buildMap(initialCapacity: capacity) {
        try $0.putBytes("bytes", payload)
        try $0.putList("nested") { try $0.addInt64(42) }
      }
      let list = try flex.buildList(initialCapacity: capacity) {
        try $0.addBytes(payload)
        try $0.addMap { try $0.putInt64("n", 42) }
      }
      XCTAssertEqual(try map.getBytes("bytes").get(8191), 255)
      XCTAssertEqual(try map.getList("nested").getInt64(0), 42)
      XCTAssertEqual(try list.getMap(1).getInt64("n"), 42)
      XCTAssertEqual(try flex.readMap(map.toBytes()).getBytes("bytes").length, 8192)
      XCTAssertEqual(try flex.readList(list.toBytes()).getBytes(0).get(8191), 255)
    }
    var invoked = false
    for capacity in [-1, 0, Int.max] {
      let code: UInt32 = capacity <= 0 ? 20 : 13
      fails(code) { _ = try flex.buildMap(initialCapacity: capacity) { _ in invoked = true } }
      fails(code) { _ = try flex.buildList(initialCapacity: capacity) { _ in invoked = true } }
    }
    XCTAssertFalse(invoked)
  }

  func testWriterRejectsForeignThreadWithoutPoisoningOwner() throws {
    final class Box: @unchecked Sendable {
      var builder: FlexMapBuilder?
      var code: UInt32?
    }
    let box = Box()
    let flex = try Flex()
    let map = try flex.buildMap { m in
      box.builder = m
      let done = DispatchSemaphore(value: 0)
      DispatchQueue.global().async {
        defer { done.signal() }
        do { try box.builder!.putNull("wrong") } catch let e as FlexFailure {
          box.code = e.code
        } catch { box.code = 0 }
      }
      done.wait()
      XCTAssertEqual(box.code, 27)
      try m.putInt64("ok", 42)
    }
    XCTAssertEqual(map.length, 1)
    XCTAssertEqual(try map.getInt64("ok"), 42)
  }

  func testTypedBuildersReadersLifetimeAndErrors() throws {
    let flex = try Flex()
    var escaped: FlexMapBuilder?
    let map = try flex.buildMap { m in
      escaped = m
      try m.putString("name", "Alice\0你好😀")
      try m.putInt64("health", 100)
      try m.putNull("null")
      try m.putBool("bool", true)
      try m.putFloat64("negative", -0.0)
      try m.putBytes("blob", [0, 255])
      try m.putInt64List("ints", [Int64.min, Int64.max])
      try m.putFloat64List("floats", [-0.0, 1.5, 1e100])
      try m.putList("tags") { l in
        try l.addString("online")
        try l.addMap { try $0.putBool("active", true) }
        try l.addList { _ in }
      }
      for (i, k) in ["", "a", "aa", "A", "é", "e\u{301}", "设置", "😀"].enumerated() {
        try m.putInt64(k, Int64(i))
      }
    }
    XCTAssertEqual(try map.getString("name").toString(), "Alice\0你好😀")
    XCTAssertEqual(try map.getInt64("health"), 100)
    XCTAssertEqual(try map.getInt64(FlexKey("health")), 100)
    XCTAssertTrue(try map.isNull("null"))
    XCTAssertTrue(try map.getBool("bool"))
    XCTAssertEqual(try map.getFloat64("negative").sign, .minus)
    XCTAssertEqual(try map.getBytes("blob").get(1), 255)
    XCTAssertEqual(try map.getInt64List("ints").get(0), Int64.min)
    XCTAssertEqual(try map.getFloat64List("floats").get(2), 1e100)
    XCTAssertTrue(try map.getList("tags").getMap(1).getBool("active"))
    XCTAssertFalse(try map.containsKey("missing"))
    XCTAssertEqual(try map.getInt64Or("missing", 42), 42)
    fails(22) { _ = try map.getInt64Or("null", 42) }
    fails(23) { _ = try map.getString("missing") }
    fails(22) { _ = try map.getFloat64("health") }
    fails(27) { try escaped!.putNull("late") }
    for (i, k) in ["", "a", "aa", "A", "é", "e\u{301}", "设置", "😀"].enumerated() {
      XCTAssertEqual(try map.getInt64(k), Int64(i))
      XCTAssertEqual(try map.getInt64(FlexKey(k)), Int64(i))
    }
    fails(25) { _ = try map.containsKey("bad\0key") }
    fails(25) { _ = try FlexKey("\0") }
    fails(26) {
      _ = try flex.buildMap { m in
        try m.putNull("x")
        try? m.putNull("x")
      }
    }
    fails(28) { _ = try flex.buildMap { m in try m.putMap("c") { _ in try m.putNull("bad") } } }
    let child = try map.getList("tags").getMap(1)
    XCTAssertTrue(try flex.readMap(child.toBytes()).getBool("active"))
    XCTAssertEqual(try flex.readMap(map.toBytes()).getInt64("health"), 100)
    let empty = try flex.buildMap {
      try $0.putInt64List("i", [])
      try $0.putFloat64List("f", [])
      try $0.putMap("m") { _ in }
    }
    XCTAssertTrue(try empty.getInt64List("i").isEmpty)
    XCTAssertTrue(try empty.getFloat64List("f").isEmpty)
    XCTAssertTrue(try empty.getMap("m").isEmpty)
    fails(24) { _ = try empty.keyAt(-1) }
    fails(24) { _ = try map.getInt64List("ints").get(2) }
    func orphan() throws -> FlexString {
      try flex.buildMap { try $0.putMap("c") { try $0.putString("x", "alive") } }.getMapAt(0)
        .getStringAt(0)
    }
    let retained = try orphan()
    XCTAssertEqual(retained.toString(), "alive")
    let healthIndex = try map.indexOf("health")
    let group = DispatchGroup()
    for _ in 0..<8 {
      group.enter()
      DispatchQueue.global().async {
        for _ in 0..<1000 { XCTAssertEqual(try? map.getInt64At(healthIndex), 100) }
        XCTAssertEqual(retained.toString(), "alive")
        group.leave()
      }
    }
    group.wait()
  }

  func testUpstreamFixtures() async throws {
    let binding = try BootstrapBinding()
    let host = try await binding.command(1, json: #"{"resources":{"data":{"validate_data":true}}}"#)
    let base = URL(fileURLWithPath: #filePath).deletingLastPathComponent().appendingPathComponent(
      "../../../../tests/fixtures/data/wire"
    ).standardizedFileURL
    try DataContract.run {
      try Data(contentsOf: base.deletingLastPathComponent().appendingPathComponent($0))
    }
    try DataContract.lifetime()
    _ = try await binding.command(7, handle: host.handle)
  }
}
