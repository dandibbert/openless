import Foundation

/// A re-signer can change the containing app ID and grant group.<new app ID>
/// without rewriting custom Info.plist keys. Only the OS may authorize a candidate.
public enum AppGroupResolution {
  public static func candidates(configured: String, bundleIdentifier: String?,
                                extensionPoint: String?) -> [String] {
    guard let bundleIdentifier, !bundleIdentifier.isEmpty else { return [configured] }
    let hostIdentifier: String
    switch extensionPoint {
    case nil:
      hostIdentifier = bundleIdentifier
    case "com.apple.keyboard-service":
      guard bundleIdentifier.hasSuffix(".keyboard") else { return [configured] }
      hostIdentifier = String(bundleIdentifier.dropLast(".keyboard".count))
    case "com.apple.widgetkit-extension":
      guard bundleIdentifier.hasSuffix(".recording") else { return [configured] }
      hostIdentifier = String(bundleIdentifier.dropLast(".recording".count))
    default:
      return [configured]
    }
    guard !hostIdentifier.isEmpty else { return [configured] }
    let resigned = "group." + hostIdentifier
    return resigned == configured ? [configured] : [configured, resigned]
  }

  public static func resolve(
    configured: String,
    bundleIdentifier: String?,
    extensionPoint: String?,
    entitledGroups: [String] = [],
    containerURL: (String) -> URL?
  ) -> Location? {
    let primary = candidates(
      configured: configured,
      bundleIdentifier: bundleIdentifier,
      extensionPoint: extensionPoint
    )
    for identifier in primary {
      if let directory = containerURL(identifier) {
        return Location(identifier: identifier, directory: directory)
      }
    }

    var fallbackSet = Set<String>()
    for raw in entitledGroups {
      let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
      guard !trimmed.isEmpty, !trimmed.contains("*"), !primary.contains(trimmed) else { continue }
      fallbackSet.insert(trimmed)
    }
    let fallbacks = fallbackSet.sorted()
    guard !fallbacks.isEmpty else { return nil }

    var authorized: [Location] = []
    for identifier in fallbacks {
      if let directory = containerURL(identifier) {
        authorized.append(Location(identifier: identifier, directory: directory))
      }
    }
    guard !authorized.isEmpty else { return nil }
    if authorized.count > 1,
      let existing = authorized.first(where: {
        FileManager.default.fileExists(
          atPath: $0.directory.appendingPathComponent("ipc/mailbox.sqlite").path
        )
      })
    {
      return existing
    }
    return authorized.first
  }

  public struct Location: Equatable, Sendable {
    public let identifier: String
    public let directory: URL
  }
}
