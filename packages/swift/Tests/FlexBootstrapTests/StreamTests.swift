import Combine
import Foundation
import XCTest

@testable import FlexBootstrap

private final class StreamValues: @unchecked Sendable {
  private let lock = NSLock()
  private var values: [FlexMap] = []
  private var output: FlexOutput?

  func append(_ map: FlexMap) { lock.withLock { values.append(map) } }

  var maps: [FlexMap] { lock.withLock { values } }

  func save(_ output: FlexOutput) { lock.withLock { self.output = output } }

  var escaped: FlexOutput? { lock.withLock { output } }
}

final class StreamTests: XCTestCase, @unchecked Sendable {
  func testAsyncBroadcastLifetimeAndErrors() async throws {
    let runtime = try FlexRuntime()
    try await runtime.initialize()
    let server = try Flex()
    let caller = try Flex()
    let args = try server.buildMap { try $0.putInt64("n", 42) }
    let state = StreamValues()
    let registration = try await server.registerStream("swift.stream") { call, output in
      state.save(output)
      switch call.method {
      case "throw":
        throw FlexRpcFailure(9004, message: "producer failed", remoteStackTrace: "stream-source:42")
      case "hold": try await Task.sleep(nanoseconds: 30_000_000_000)
      case "empty": break
      case "concurrent":
        try await withThrowingTaskGroup(of: Void.self) { group in
          for _ in 0..<12 { group.addTask { try await output.send(call.args) } }
          try await group.waitForAll()
        }
      default:
        for _ in 0..<3 { try await output.send(call.args) }
      }
    }
    let connection = try await caller.lookup("swift.stream")
    do {
      _ = try await connection.call("normal", args)
      XCTFail("mode")
    } catch let e as FlexRpcFailure { XCTAssertEqual(e.code, 39) }
    let idle = try await connection.openStream("normal", args)
    XCTAssertNil(state.escaped)
    idle.close()
    idle.close()
    do {
      try await idle.waitUntilDone()
      XCTFail("close")
    } catch let e as FlexRpcFailure { XCTAssertEqual(e.code, 31) }
    let closed = expectation(description: "closed subscription")
    let closedSubscription = idle.messages.sink(
      receiveCompletion: { value in
        if case .failure(let e) = value {
          XCTAssertEqual(e.code, 40)
          closed.fulfill()
        }
      }, receiveValue: { _ in XCTFail("closed data") })
    await fulfillment(of: [closed], timeout: 2)
    withExtendedLifetime(closedSubscription) {}
    let timed = try await connection.openStream("normal", args, timeoutMillis: 1)
    do {
      try await timed.waitUntilDone()
      XCTFail("deadline")
    } catch let e as FlexRpcFailure { XCTAssertEqual(e.code, 32) }
    XCTAssertNil(state.escaped)
    for (method, count) in [("normal", 3), ("empty", 0), ("concurrent", 12)] {
      let stream = try await connection.openStream(method, args)
      let values = StreamValues()
      let complete = expectation(description: method)
      let subscription = stream.messages.sink(
        receiveCompletion: { value in
          if case .failure(let error) = value { XCTFail("\(error)") }
          complete.fulfill()
        }, receiveValue: { values.append($0) })
      try await stream.waitUntilDone()
      await fulfillment(of: [complete], timeout: 2)
      XCTAssertEqual(values.maps.count, count)
      XCTAssertTrue(try values.maps.allSatisfy { try $0.getInt64("n") == 42 })
      let late = expectation(description: "late completion")
      let lateSubscription = stream.messages.sink(
        receiveCompletion: { _ in late.fulfill() }, receiveValue: { _ in XCTFail("replay") })
      await fulfillment(of: [late], timeout: 2)
      withExtendedLifetime((subscription, lateSubscription)) {}
    }
    do {
      try await state.escaped!.send(args)
      XCTFail("escaped output")
    } catch let e as FlexRpcFailure { XCTAssertEqual(e.code, 40) }
    let failed = try await connection.openStream("throw", args)
    let failure = expectation(description: "producer failure")
    let subscription = failed.messages.sink(
      receiveCompletion: { value in
        if case .failure(let e) = value {
          XCTAssertEqual(e.code, 9004)
          XCTAssertEqual(e.remoteStackTrace, "stream-source:42")
          failure.fulfill()
        }
      }, receiveValue: { _ in XCTFail("error data") })
    do {
      try await failed.waitUntilDone()
      XCTFail("error done")
    } catch let e as FlexRpcFailure { XCTAssertEqual(e.code, 9004) }
    await fulfillment(of: [failure], timeout: 2)
    withExtendedLifetime(subscription) {}
    let held = try await connection.openStream("hold", args)
    let heldSubscription = held.messages.sink(receiveCompletion: { _ in }, receiveValue: { _ in })
    held.close()
    do {
      try await held.waitUntilDone()
      XCTFail("canceled")
    } catch let e as FlexRpcFailure { XCTAssertEqual(e.code, 31) }
    withExtendedLifetime(heldSubscription) {}
    try await registration.unregister()
    try await server.close()
    try await caller.close()
    try await runtime.shutdown()
  }

  func testCombineDemandDropsAndSubscriptionCancelDoesNotClose() async throws {
    let runtime = try FlexRuntime()
    try await runtime.initialize()
    let server = try Flex()
    let caller = try Flex()
    let args = try server.buildMap { try $0.putInt64("n", 42) }
    let registration = try await server.registerStream("swift.stream.demand") { call, output in
      for _ in 0..<5 { try await output.send(call.args) }
    }
    let connection = try await caller.lookup("swift.stream.demand")
    let stream = try await connection.openStream("normal", args)
    let subscriber = OneMessageSubscriber()
    stream.messages.subscribe(subscriber)
    try await stream.waitUntilDone()
    XCTAssertEqual(subscriber.count, 1)
    let second = try await connection.openStream("normal", args)
    let subscription = second.messages.sink(receiveCompletion: { _ in }, receiveValue: { _ in })
    subscription.cancel()
    try await second.waitUntilDone()
    try await registration.unregister()
    try await server.close()
    try await caller.close()
    try await runtime.shutdown()
  }
}

private final class OneMessageSubscriber: Subscriber, @unchecked Sendable {
  typealias Input = FlexMap

  typealias Failure = FlexRpcFailure

  private let lock = NSLock()
  private var received = 0

  var count: Int { lock.withLock { received } }

  func receive(subscription: any Subscription) { subscription.request(.max(1)) }

  func receive(_ input: FlexMap) -> Subscribers.Demand {
    lock.withLock { received += 1 }
    return .none
  }

  func receive(completion: Subscribers.Completion<FlexRpcFailure>) {}
}
