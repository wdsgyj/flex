import Combine
import Foundation

/// One broadcast RPC session. Canceling subscriptions does not close the session.
public final class FlexStream: @unchecked Sendable {
  private let lock = NSLock()
  private let delivery = DispatchQueue(label: "dev.flex.stream.delivery")
  private let subject = PassthroughSubject<FlexMap, FlexRpcFailure>()
  private let request: UInt64
  private let method: String
  private var started = false
  private var closed = false
  private var result: Result<Void, FlexRpcFailure>?
  private var waiters: [CheckedContinuation<Void, any Error>] = []

  init(_ request: UInt64, _ method: String) {
    self.request = request
    self.method = method
  }

  public var messages: AnyPublisher<FlexMap, FlexRpcFailure> {
    Messages(stream: self).eraseToAnyPublisher()
  }

  public func waitUntilDone() async throws {
    try await withCheckedThrowingContinuation { continuation in
      let terminal = lock.withLock { () -> Result<Void, FlexRpcFailure>? in
        if let result { return result }
        waiters.append(continuation)
        return nil
      }
      if let terminal { continuation.resume(with: terminal.mapError { $0 as any Error }) }
    }
  }

  public func close() {
    let first = lock.withLock {
      if closed { return false }
      closed = true
      return true
    }
    if first { _ = rpcRaw(8, request) }
  }

  private func start() {
    let first = lock.withLock {
      if started || closed || result != nil { return false }
      started = true
      return true
    }
    if first {
      let status = rpcRaw(13, request, 0, 0, method).0
      if status != 0 { close() }
    }
  }

  func accept(_ value: FlexMap) {
    delivery.async { [self] in
      if lock.withLock({ !closed && result == nil }) { subject.send(value) }
      _ = rpcRaw(15, request)
    }
  }

  func finish(_ error: FlexRpcFailure?) {
    let terminal: Result<Void, FlexRpcFailure>
    if let error { terminal = .failure(error) } else { terminal = .success(Void()) }
    let pending = lock.withLock { () -> [CheckedContinuation<Void, any Error>]? in
      if result != nil { return nil }
      result = terminal
      let pending = waiters
      waiters.removeAll()
      return pending
    }
    guard let pending else { return }
    delivery.async { [self] in
      if let error {
        subject.send(completion: .failure(error))
      } else {
        subject.send(completion: .finished)
      }
    }
    for waiter in pending { waiter.resume(with: terminal.mapError { $0 as any Error }) }
  }

  private struct Messages: Publisher {
    typealias Output = FlexMap

    typealias Failure = FlexRpcFailure

    let stream: FlexStream

    func receive<S: Subscriber>(subscriber: S)
    where S.Input == FlexMap, S.Failure == FlexRpcFailure {
      if stream.lock.withLock({ stream.closed }) {
        Fail<FlexMap, FlexRpcFailure>(error: FlexRpcFailure(40)).receive(subscriber: subscriber)
      } else {
        stream.subject.receive(subscriber: subscriber)
        // Install the subscriber, including its initial demand, before starting.
        stream.start()
      }
    }
  }
}

/// Valid for the handler's async lifetime. Await every send before returning.
public final class FlexOutput: @unchecked Sendable {
  private struct Pending {
    let map: FlexMap
    let continuation: CheckedContinuation<Void, any Error>
  }

  private let lock = NSLock()
  private let request: UInt64
  private let limit = ResourceLimits().streamSends
  private var active = true
  private var pending: [Pending] = []
  private var task: Task<Void, Never>?

  init(_ request: UInt64) { self.request = request }

  public func send(_ map: FlexMap) async throws {
    try Task.checkCancellation()
    try await withCheckedThrowingContinuation { continuation in
      let result = lock.withLock { () -> (UInt32, Bool) in
        if !active { return (40, false) }
        if pending.count >= limit { return (13, false) }
        pending.append(Pending(map: map, continuation: continuation))
        return (0, pending.count == 1)
      }
      if result.0 != 0 {
        continuation.resume(throwing: FlexRpcFailure(result.0))
      } else if result.1 {
        submit(map)
      }
    }
  }

  private func submit(_ map: FlexMap) {
    do {
      let status = try map.rpcBorrow { rpcRaw(14, request, 0, $0).0 }
      if status != 0 { stop(FlexRpcFailure(status)) }
    } catch { stop(FlexRpcFailure(36, message: String(describing: error))) }
  }

  func accepted() {
    let values = lock.withLock { () -> (Pending?, FlexMap?) in
      guard !pending.isEmpty else { return (nil, nil) }
      let first = pending.removeFirst()
      return (first, pending.first?.map)
    }
    values.0?.continuation.resume()
    if let next = values.1 { submit(next) }
  }

  func setTask(_ task: Task<Void, Never>) {
    if lock.withLock({
      self.task = task
      return !active
    }) {
      task.cancel()
    }
  }

  func stop(_ error: FlexRpcFailure = FlexRpcFailure(40)) {
    let values = lock.withLock { () -> ([Pending], Task<Void, Never>?) in
      active = false
      let values = pending
      pending.removeAll()
      let task = self.task
      self.task = nil
      return (values, task)
    }
    for pending in values.0 { pending.continuation.resume(throwing: error) }
    values.1?.cancel()
  }
}
