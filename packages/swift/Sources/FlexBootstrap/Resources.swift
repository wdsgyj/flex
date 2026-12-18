import Foundation

#if canImport(FlexRuntime)
  import FlexRuntime
#else
  import CFlexRuntime
#endif

// Capture once per builder/owner. Never perform FFI per key or field.
struct ResourceLimits: Sendable {
  let values: [UInt64]

  init() {
    var values = [UInt64](repeating: 0, count: 14)
    precondition(flex_resource_limits(&values) == 0, "Core resource policy unavailable")
    self.values = values
  }

  var bytes: Int { Int(values[0]) }

  var depth: Int { Int(values[1]) }

  var elements: Int { Int(values[2]) }

  var work: Int { Int(values[3]) }

  var metadata: Int { Int(values[4]) }

  var initialMetadata: Int { Int(values[5]) }

  var method: Int { Int(values[6]) }

  var timeout: UInt64 { values[7] }

  var errorMessage: Int { Int(values[11]) }

  var streamSends: Int { Int(values[13]) }

  var errorStack: Int { Int(values[12]) }
}
