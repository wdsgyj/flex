import Foundation

public struct FlexDebugLink: Sendable {
  public let relation: String, target: String

  init(_ v: [String: Any]) {
    relation = v["relation"] as! String
    target = v["target"] as! String
  }
}

/// Copied diagnostics, with no reference to runtime resources.
public struct FlexDebugResource: Sendable {
  public let id: String, kind: String, state: String, detailsJson: String
  public let links: [FlexDebugLink]

  init(_ v: [String: Any]) {
    id = v["id"] as! String
    kind = v["kind"] as! String
    state = v["state"] as! String
    detailsJson = debugJSON(v["attributes"]!)
    links = (v["links"] as! [[String: Any]]).map(FlexDebugLink.init)
  }
}

public struct FlexDebugSource: Sendable {
  public let source: String, nextCursor: String?, eventsJson: String
  public let total: Int, collectedMicros: UInt64
  public let resources: [FlexDebugResource]

  init(_ v: [String: Any]) {
    let data = v["data"] as! [String: Any]
    source = v["source"] as! String
    nextCursor = data["nextCursor"] as? String
    eventsJson = debugJSON(data["events"] ?? NSNull())
    total = data["total"] as? Int ?? 0
    collectedMicros = (v["collected_us"] as! NSNumber).uint64Value
    resources = debugResources(data["resources"])
  }
}

public struct FlexDebugMissingSource: Sendable {
  public let source: String, code: UInt32

  init(_ v: [String: Any]) {
    source = v["source"] as! String
    code = (v["code"] as! NSNumber).uint32Value
  }
}

public struct FlexDebugSnapshot: Sendable {
  public let sources: [FlexDebugSource], missingSources: [FlexDebugMissingSource]
  public let complete: Bool

  init(_ v: [String: Any]) {
    sources = (v["sources"] as! [[String: Any]]).map(FlexDebugSource.init)
    missingSources = (v["missingSources"] as! [[String: Any]]).map(FlexDebugMissingSource.init)
    complete = v["complete"] as! Bool
  }
}

public struct FlexDebugRetention: Sendable {
  public let resources: [FlexDebugResource], partial: Bool

  init(_ v: [String: Any]) {
    resources = debugResources(v["resources"])
    partial = v["partial"] as! Bool
  }
}

private func debugResources(_ value: Any?) -> [FlexDebugResource] {
  (value as? [[String: Any]] ?? []).map(FlexDebugResource.init)
}

private func debugJSON(_ value: Any) -> String {
  String(
    decoding: try! JSONSerialization.data(
      withJSONObject: value, options: [.fragmentsAllowed, .sortedKeys]), as: UTF8.self)
}

private func debugObject(_ text: String) throws -> [String: Any] {
  guard let value = try JSONSerialization.jsonObject(with: Data(text.utf8)) as? [String: Any] else {
    throw FlexFailure(16)
  }
  return value
}

/// Host opt-in: debug.enabled, and debug.remote on both sides for peer queries.
public struct FlexDebug: Sendable {
  public init() {}

  private func request(_ json: String) async throws -> String {
    do { return try await BootstrapBinding().command(13, json: json).json } catch let error
      as BootstrapFailure
    { throw FlexFailure(error.code) }
  }

  public func snapshot(
    includePeers: Bool = false, source: String = "", cursor: String = "", limit: Int? = nil,
    timeoutMillis: Int? = nil, eventAfter: UInt64 = 0
  ) async throws -> FlexDebugSnapshot {
    let query = debugJSON([
      "action": "snapshot", "include_peers": includePeers, "source": source, "cursor": cursor,
      "limit": limit ?? Int(ResourceLimits().values[8]),
      "timeout_ms": timeoutMillis ?? Int(ResourceLimits().values[9]), "event_after": eventAfter,
    ])
    return try FlexDebugSnapshot(debugObject(await request(query)))
  }

  private func one(_ action: String, _ id: String, _ source: String) async throws -> String {
    let text = try await request(debugJSON(["action": action, "id": id, "source": source]))
    let reply = try debugObject(text)
    let missing = reply["missingSources"] as! [[String: Any]]
    if let first = missing.first { throw FlexFailure((first["code"] as! NSNumber).uint32Value) }
    return debugJSON((reply["sources"] as! [[String: Any]])[0]["data"]!)
  }

  public func inspect(_ resourceId: String, source: String = "") async throws -> FlexDebugResource?
  {
    let text = try await one("inspect", resourceId, source)
    return (try debugObject(text)["resource"] as? [String: Any]).map(FlexDebugResource.init)
  }

  public func explainRetention(_ storageId: String, source: String = "") async throws
    -> FlexDebugRetention
  {
    try FlexDebugRetention(debugObject(await one("explainRetention", storageId, source)))
  }
}

extension Flex { public var debug: FlexDebug { FlexDebug() } }
