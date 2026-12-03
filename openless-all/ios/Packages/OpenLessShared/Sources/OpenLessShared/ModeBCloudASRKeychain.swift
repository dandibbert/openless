import Foundation
#if canImport(Security)
import Security
#endif

public enum ModeBKeychainError: Error, LocalizedError, Equatable, Sendable {
  case unavailable
  case encodingFailed
  case osStatus(Int32)

  public var errorDescription: String? {
    switch self {
    case .unavailable:
      return "共享密钥库在当前环境不可用。"
    case .encodingFailed:
      return "共享 ASR 配置编码失败。"
    case .osStatus(let code):
      if code == -34018 {
        return "共享 Keychain 权限未生效（-34018），请检查签名证书的 keychain-access-groups 配置。"
      }
      return "共享 Keychain 操作失败（\(code)）。"
    }
  }
}

public enum ModeBCloudASRKeychain: Sendable {
  public static let service = "app.openless.ios.modeb.cloud-asr.v1"
  public static let account = "active"
  private static let probeService = "app.openless.ios.team-prefix-probe.v1"
  private static let cachedPrefix = TeamPrefixCache()

  public static func save(_ config: ModeBCloudASRConfig?, appGroupIdentifier: String) throws {
    #if canImport(Security)
    let accessGroup = resolveSharedAccessGroup(appGroupIdentifier: appGroupIdentifier)
    guard let config, config.isConfigured else {
      try delete(appGroupIdentifier: appGroupIdentifier, accessGroupOverride: accessGroup)
      return
    }
    let encoder = JSONEncoder()
    encoder.dateEncodingStrategy = .iso8601
    let data = try encoder.encode(config)

    var query = baseQuery(accessGroup: accessGroup)
    let deleteStatus = SecItemDelete(query as CFDictionary)
    if deleteStatus != errSecSuccess && deleteStatus != errSecItemNotFound {
      throw ModeBKeychainError.osStatus(deleteStatus)
    }

    query[kSecValueData] = data
    query[kSecAttrAccessible] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
    let addStatus = SecItemAdd(query as CFDictionary, nil)
    guard addStatus == errSecSuccess else {
      throw ModeBKeychainError.osStatus(addStatus)
    }
    #else
    throw ModeBKeychainError.unavailable
    #endif
  }

  public static func load(appGroupIdentifier: String) throws -> ModeBCloudASRConfig? {
    #if canImport(Security)
    let accessGroup = resolveSharedAccessGroup(appGroupIdentifier: appGroupIdentifier)
    var query = baseQuery(accessGroup: accessGroup)
    query[kSecReturnData] = kCFBooleanTrue
    query[kSecMatchLimit] = kSecMatchLimitOne

    var item: CFTypeRef?
    let status = SecItemCopyMatching(query as CFDictionary, &item)
    if status == errSecItemNotFound {
      return nil
    }
    guard status == errSecSuccess else {
      throw ModeBKeychainError.osStatus(status)
    }
    guard let data = item as? Data else {
      return nil
    }
    let decoder = JSONDecoder()
    decoder.dateDecodingStrategy = .iso8601
    let config = try decoder.decode(ModeBCloudASRConfig.self, from: data)
    return config.isConfigured ? config : nil
    #else
    throw ModeBKeychainError.unavailable
    #endif
  }

  public static func delete(appGroupIdentifier: String) throws {
    #if canImport(Security)
    let accessGroup = resolveSharedAccessGroup(appGroupIdentifier: appGroupIdentifier)
    try delete(appGroupIdentifier: appGroupIdentifier, accessGroupOverride: accessGroup)
    #else
    throw ModeBKeychainError.unavailable
    #endif
  }

  #if canImport(Security)
  private static func delete(appGroupIdentifier _: String, accessGroupOverride: String?) throws {
    let query = baseQuery(accessGroup: accessGroupOverride)
    let status = SecItemDelete(query as CFDictionary)
    if status != errSecSuccess && status != errSecItemNotFound {
      throw ModeBKeychainError.osStatus(status)
    }
  }

  private static func baseQuery(accessGroup: String?) -> [CFString: Any] {
    var query: [CFString: Any] = [
      kSecClass: kSecClassGenericPassword,
      kSecAttrService: service,
      kSecAttrAccount: account,
    ]
    if let accessGroup, !accessGroup.isEmpty {
      query[kSecAttrAccessGroup] = accessGroup
    }
    return query
  }

  private static func resolveSharedAccessGroup(appGroupIdentifier: String) -> String? {
    let trimmed = appGroupIdentifier.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !trimmed.isEmpty else { return nil }
    guard let prefix = resolveTeamPrefix() else { return nil }
    return prefix + trimmed
  }

  private static func resolveTeamPrefix() -> String? {
    if let cached = cachedPrefix.get() {
      return cached.isEmpty ? nil : cached
    }

    let probeAccount = Bundle.main.bundleIdentifier ?? "probe"
    let base: [CFString: Any] = [
      kSecClass: kSecClassGenericPassword,
      kSecAttrService: probeService,
      kSecAttrAccount: probeAccount,
    ]
    var addQuery = base
    addQuery[kSecValueData] = Data([0x01])
    addQuery[kSecAttrAccessible] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
    addQuery[kSecReturnAttributes] = kCFBooleanTrue

    _ = SecItemDelete(base as CFDictionary)
    var result: CFTypeRef?
    let status = SecItemAdd(addQuery as CFDictionary, &result)
    _ = SecItemDelete(base as CFDictionary)

    guard status == errSecSuccess,
      let attrs = result as? [CFString: Any],
      let group = attrs[kSecAttrAccessGroup] as? String,
      let dot = group.firstIndex(of: ".")
    else {
      return nil
    }
    let teamID = String(group[..<dot])
    // Apple Team ID prefixes are 10 uppercase alphanumeric characters followed by '.'.
    guard teamID.count == 10,
      teamID.allSatisfy({ $0.isASCII && ($0.isLetter || $0.isNumber) })
    else {
      cachedPrefix.set("")
      return nil
    }
    let prefix = teamID + "."
    cachedPrefix.set(prefix)
    return prefix
  }
  #endif
}

private final class TeamPrefixCache: @unchecked Sendable {
  private let lock = NSLock()
  private var value: String?

  func get() -> String? {
    lock.lock()
    defer { lock.unlock() }
    return value
  }

  func set(_ next: String) {
    lock.lock()
    defer { lock.unlock() }
    value = next
  }
}
