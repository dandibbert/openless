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
  public static let defaultAppGroupIdentifier = "group.app.openless.ios"
  public static let mailboxFallbackKey = "modeb.cloud_asr.config.v1"
  private static let probeService = "app.openless.ios.team-prefix-probe.v1"
  private static let cachedPrefix = TeamPrefixCache()
  private static let missingEntitlementStatus: Int32 = -34018

  public static func save(
    _ config: ModeBCloudASRConfig?,
    appGroupIdentifier: String,
    fallbackMailbox: Mailbox? = nil
  ) throws {
    guard let config, config.isConfigured else {
      try delete(appGroupIdentifier: appGroupIdentifier, fallbackMailbox: fallbackMailbox)
      return
    }

    #if canImport(Security)
    let encoder = JSONEncoder()
    encoder.dateEncodingStrategy = .iso8601
    let data = try encoder.encode(config)

    let groups = resolveCandidateAccessGroups(appGroupIdentifier: appGroupIdentifier)
    var sawMissingEntitlement = groups.isEmpty

    for accessGroup in groups {
      var query = baseQuery(accessGroup: accessGroup)
      let deleteStatus = SecItemDelete(query as CFDictionary)
      if deleteStatus == missingEntitlementStatus {
        sawMissingEntitlement = true
        continue
      }
      if deleteStatus != errSecSuccess && deleteStatus != errSecItemNotFound {
        throw ModeBKeychainError.osStatus(deleteStatus)
      }

      query[kSecValueData] = data
      query[kSecAttrAccessible] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
      let addStatus = SecItemAdd(query as CFDictionary, nil)
      if addStatus == errSecSuccess {
        try? fallbackMailbox?.set(config, for: mailboxFallbackKey)
        return
      }
      if addStatus == missingEntitlementStatus {
        sawMissingEntitlement = true
        continue
      }
      throw ModeBKeychainError.osStatus(addStatus)
    }

    if let fallbackMailbox {
      try fallbackMailbox.set(config, for: mailboxFallbackKey)
      return
    }
    throw sawMissingEntitlement ? ModeBKeychainError.osStatus(missingEntitlementStatus) : ModeBKeychainError.unavailable
    #else
    if let fallbackMailbox {
      try fallbackMailbox.set(config, for: mailboxFallbackKey)
      return
    }
    throw ModeBKeychainError.unavailable
    #endif
  }

  public static func load(
    appGroupIdentifier: String,
    fallbackMailbox: Mailbox? = nil
  ) throws -> ModeBCloudASRConfig? {
    #if canImport(Security)
    let groups = resolveCandidateAccessGroups(appGroupIdentifier: appGroupIdentifier)
    let decoder = JSONDecoder()
    decoder.dateDecodingStrategy = .iso8601

    for accessGroup in groups {
      var query = baseQuery(accessGroup: accessGroup)
      query[kSecReturnData] = kCFBooleanTrue
      query[kSecMatchLimit] = kSecMatchLimitOne

      var item: CFTypeRef?
      let status = SecItemCopyMatching(query as CFDictionary, &item)
      if status == errSecItemNotFound || status == missingEntitlementStatus {
        continue
      }
      guard status == errSecSuccess else {
        throw ModeBKeychainError.osStatus(status)
      }
      if let data = item as? Data,
        let config = try? decoder.decode(ModeBCloudASRConfig.self, from: data),
        config.isConfigured
      {
        return config
      }
    }

    if let fallback = try fallbackMailbox?.value(ModeBCloudASRConfig.self, for: mailboxFallbackKey),
      fallback.isConfigured
    {
      return fallback
    }
    return nil
    #else
    if let fallback = try fallbackMailbox?.value(ModeBCloudASRConfig.self, for: mailboxFallbackKey),
      fallback.isConfigured
    {
      return fallback
    }
    throw ModeBKeychainError.unavailable
    #endif
  }

  public static func delete(
    appGroupIdentifier: String,
    fallbackMailbox: Mailbox? = nil
  ) throws {
    #if canImport(Security)
    for accessGroup in resolveCandidateAccessGroups(appGroupIdentifier: appGroupIdentifier) {
      let query = baseQuery(accessGroup: accessGroup)
      let status = SecItemDelete(query as CFDictionary)
      if status == errSecSuccess || status == errSecItemNotFound || status == missingEntitlementStatus {
        continue
      }
      throw ModeBKeychainError.osStatus(status)
    }
    try fallbackMailbox?.removeValue(for: mailboxFallbackKey)
    #else
    if let fallbackMailbox {
      try fallbackMailbox.removeValue(for: mailboxFallbackKey)
      return
    }
    throw ModeBKeychainError.unavailable
    #endif
  }

  #if canImport(Security)
  private static func baseQuery(accessGroup: String) -> [CFString: Any] {
    [
      kSecClass: kSecClassGenericPassword,
      kSecAttrService: service,
      kSecAttrAccount: account,
      kSecAttrAccessGroup: accessGroup,
    ]
  }

  private static func resolveCandidateAccessGroups(appGroupIdentifier: String) -> [String] {
    let prefix = resolveTeamPrefix()
    var groups: [String] = []
    func appendUnique(_ value: String) {
      let trimmed = value.trimmingCharacters(in: .whitespacesAndNewlines)
      guard !trimmed.isEmpty, !trimmed.contains("*"), !groups.contains(trimmed) else { return }
      groups.append(trimmed)
    }

    let trimmed = appGroupIdentifier.trimmingCharacters(in: .whitespacesAndNewlines)
    if let prefix {
      if !trimmed.isEmpty {
        appendUnique(prefix + trimmed)
      }
      if trimmed != defaultAppGroupIdentifier {
        appendUnique(prefix + defaultAppGroupIdentifier)
      }
    }
    for explicit in EntitlementInspector.current().keychainAccessGroups {
      appendUnique(explicit)
    }
    return groups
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

    if status == errSecSuccess,
      let attrs = result as? [CFString: Any],
      let group = attrs[kSecAttrAccessGroup] as? String,
      let dot = group.firstIndex(of: ".")
    {
      let teamID = String(group[..<dot])
      // Apple Team ID prefixes are 10 uppercase alphanumeric characters followed by '.'.
      if teamID.count == 10,
        teamID.allSatisfy({ $0.isASCII && ($0.isLetter || $0.isNumber) })
      {
        let prefix = teamID + "."
        cachedPrefix.set(prefix)
        return prefix
      }
    }

    if let entitlementPrefix = EntitlementInspector.current().teamPrefix {
      cachedPrefix.set(entitlementPrefix)
      return entitlementPrefix
    }

    cachedPrefix.set("")
    return nil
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
