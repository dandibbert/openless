import Foundation

public struct BinaryEntitlements: Equatable, Sendable {
  public let applicationGroups: [String]
  public let keychainAccessGroups: [String]
  public let applicationIdentifier: String?
  public let teamIdentifier: String?

  public static let empty = BinaryEntitlements(
    applicationGroups: [],
    keychainAccessGroups: [],
    applicationIdentifier: nil,
    teamIdentifier: nil
  )

  public init(
    applicationGroups: [String],
    keychainAccessGroups: [String],
    applicationIdentifier: String?,
    teamIdentifier: String?
  ) {
    self.applicationGroups = applicationGroups
    self.keychainAccessGroups = keychainAccessGroups
    self.applicationIdentifier = applicationIdentifier
    self.teamIdentifier = teamIdentifier
  }

  public var teamPrefix: String? {
    if let teamIdentifier {
      let trimmed = teamIdentifier.trimmingCharacters(in: .whitespacesAndNewlines)
      if Self.isValidTeamID(trimmed) {
        return trimmed + "."
      }
    }
    if let applicationIdentifier,
      let dot = applicationIdentifier.firstIndex(of: ".")
    {
      let candidate = String(applicationIdentifier[..<dot])
      if Self.isValidTeamID(candidate) {
        return candidate + "."
      }
    }
    return nil
  }

  private static func isValidTeamID(_ value: String) -> Bool {
    value.count == 10 && value.allSatisfy { $0.isASCII && ($0.isLetter || $0.isNumber) }
  }
}

public enum EntitlementInspector: Sendable {
  private static let cachedCurrent = CurrentEntitlementsCache()

  public static func current() -> BinaryEntitlements {
    cachedCurrent.get {
      inspect(
        executableURL: Bundle.main.executableURL,
        mobileProvisionURL: mobileProvisionURL(for: Bundle.main)
      )
    }
  }

  public static func mobileProvisionURL(for bundle: Bundle) -> URL? {
    if let embedded = bundle.url(forResource: "embedded", withExtension: "mobileprovision") {
      return embedded
    }
    // App extensions live at <App>.app/PlugIns/<Ext>.appex and can read the parent app's profile.
    let parentProfile = bundle.bundleURL
      .deletingLastPathComponent()
      .deletingLastPathComponent()
      .appendingPathComponent("embedded.mobileprovision")
    if FileManager.default.fileExists(atPath: parentProfile.path) {
      return parentProfile
    }
    return nil
  }

  public static func inspect(executableURL: URL?, mobileProvisionURL: URL?) -> BinaryEntitlements {
    let fromMachO = executableURL.flatMap { parseMachOEntitlements(at: $0) }
    let fromProfile = mobileProvisionURL.flatMap { parseMobileProvisionEntitlements(at: $0) }

    var appGroups: [String] = []
    var keychainGroups: [String] = []
    for source in [fromMachO, fromProfile].compactMap({ $0 }) {
      for group in source.applicationGroups where !group.isEmpty && !appGroups.contains(group) {
        appGroups.append(group)
      }
      for group in source.keychainAccessGroups where !group.isEmpty && !keychainGroups.contains(group) {
        keychainGroups.append(group)
      }
    }

    return BinaryEntitlements(
      applicationGroups: appGroups,
      keychainAccessGroups: keychainGroups,
      applicationIdentifier: fromMachO?.applicationIdentifier ?? fromProfile?.applicationIdentifier,
      teamIdentifier: fromMachO?.teamIdentifier ?? fromProfile?.teamIdentifier
    )
  }

  public static func parseMachOEntitlements(at url: URL) -> BinaryEntitlements? {
    guard let handle = try? FileHandle(forReadingFrom: url) else { return nil }
    defer { try? handle.close() }

    guard let prefix = try? handle.read(upToCount: 4096), prefix.count >= 28 else {
      return nil
    }

    let magicBE = readUInt32BE(prefix, at: 0)
    let magicLE = readUInt32LE(prefix, at: 0)

    var sliceOffsets: [UInt64] = []
    if magicBE == 0xcafebabe || magicBE == 0xcafebabf {
      let isFat64 = (magicBE == 0xcafebabf)
      let nfat = Int(readUInt32BE(prefix, at: 4) ?? 0)
      guard (1...32).contains(nfat) else { return nil }
      let entrySize = isFat64 ? 32 : 20
      guard 8 + nfat * entrySize <= prefix.count else { return nil }
      var slices: [(cpuType: UInt32, offset: UInt64)] = []
      for idx in 0..<nfat {
        let base = 8 + idx * entrySize
        guard let cpuType = readUInt32BE(prefix, at: base) else { continue }
        let offset: UInt64?
        if isFat64 {
          offset = readUInt64BE(prefix, at: base + 8)
        } else {
          offset = readUInt32BE(prefix, at: base + 8).map(UInt64.init)
        }
        if let offset {
          slices.append((cpuType: cpuType, offset: offset))
        }
      }
      let arm64CPU: UInt32 = 0x0100_000c
      slices.sort { lhs, rhs in
        (lhs.cpuType == arm64CPU ? 0 : 1) < (rhs.cpuType == arm64CPU ? 0 : 1)
      }
      sliceOffsets = slices.map(\.offset)
    } else if magicLE == 0xfeed_facf || magicLE == 0xfeed_face {
      sliceOffsets = [0]
    } else {
      return nil
    }

    for sliceOffset in sliceOffsets {
      if let parsed = parseMachOSliceEntitlements(handle: handle, sliceOffset: sliceOffset) {
        return parsed
      }
    }
    return nil
  }

  public static func parseMobileProvisionEntitlements(at url: URL) -> BinaryEntitlements? {
    guard let attrs = try? FileManager.default.attributesOfItem(atPath: url.path),
      let size = (attrs[.size] as? NSNumber)?.intValue,
      size > 0, size <= 4 * 1024 * 1024,
      let data = try? Data(contentsOf: url)
    else {
      return nil
    }
    let plistStartMarkers = ["<?xml", "<plist"].compactMap { $0.data(using: .utf8) }
    guard let startRange = plistStartMarkers.compactMap({ data.range(of: $0) }).min(by: { $0.lowerBound < $1.lowerBound }),
      let endToken = "</plist>".data(using: .utf8),
      let endRange = data.range(of: endToken, options: [], in: startRange.lowerBound..<data.endIndex)
    else {
      return nil
    }
    let xmlData = data.subdata(in: startRange.lowerBound..<endRange.upperBound)
    guard let root = try? PropertyListSerialization.propertyList(from: xmlData, options: [], format: nil) as? [String: Any],
      let entitlements = root["Entitlements"] as? [String: Any]
    else {
      return nil
    }
    return extractEntitlements(from: entitlements)
  }

  private static func parseMachOSliceEntitlements(handle: FileHandle, sliceOffset: UInt64) -> BinaryEntitlements? {
    do {
      try handle.seek(toOffset: sliceOffset)
      guard let header = try handle.read(upToCount: 32), header.count >= 28 else { return nil }
      let magic = readUInt32LE(header, at: 0)
      let headerSize: Int
      if magic == 0xfeed_facf, header.count >= 32 {
        headerSize = 32
      } else if magic == 0xfeed_face {
        headerSize = 28
      } else {
        return nil
      }

      guard let ncmdsRaw = readUInt32LE(header, at: 16),
        let sizeofcmdsRaw = readUInt32LE(header, at: 20)
      else { return nil }
      let ncmds = Int(ncmdsRaw)
      let sizeofcmds = Int(sizeofcmdsRaw)
      guard ncmds > 0, ncmds <= 4096, sizeofcmds >= 8, sizeofcmds <= 2 * 1024 * 1024 else {
        return nil
      }

      try handle.seek(toOffset: sliceOffset + UInt64(headerSize))
      guard let commands = try handle.read(upToCount: sizeofcmds), commands.count == sizeofcmds else {
        return nil
      }

      var cursor = 0
      for _ in 0..<ncmds {
        guard cursor + 8 <= commands.count,
          let cmd = readUInt32LE(commands, at: cursor),
          let cmdsizeRaw = readUInt32LE(commands, at: cursor + 4)
        else { break }
        let cmdsize = Int(cmdsizeRaw)
        guard cmdsize >= 8, cursor + cmdsize <= commands.count else { break }

        if cmd == 0x1d, cmdsize >= 16,
          let dataoff = readUInt32LE(commands, at: cursor + 8),
          let datasizeRaw = readUInt32LE(commands, at: cursor + 12)
        {
          let datasize = Int(datasizeRaw)
          guard datasize >= 12, datasize <= 4 * 1024 * 1024 else { return nil }
          try handle.seek(toOffset: sliceOffset + UInt64(dataoff))
          guard let sigData = try handle.read(upToCount: datasize), sigData.count == datasize else {
            return nil
          }
          return parseCodeSignatureSuperBlob(sigData)
        }
        cursor += cmdsize
      }
      return nil
    } catch {
      return nil
    }
  }

  private static func parseCodeSignatureSuperBlob(_ sigData: Data) -> BinaryEntitlements? {
    guard sigData.count >= 12,
      readUInt32BE(sigData, at: 0) == 0xfade_0cc0,
      let countRaw = readUInt32BE(sigData, at: 8)
    else {
      return nil
    }
    let count = Int(countRaw)
    guard count > 0, count <= 64, 12 + count * 8 <= sigData.count else {
      return nil
    }
    for index in 0..<count {
      let base = 12 + index * 8
      guard let slotType = readUInt32BE(sigData, at: base),
        let slotOffsetRaw = readUInt32BE(sigData, at: base + 4)
      else { continue }
      let slotOffset = Int(slotOffsetRaw)
      if slotType == 5, slotOffset >= 12, slotOffset + 8 <= sigData.count,
        readUInt32BE(sigData, at: slotOffset) == 0xfade_7171,
        let blobLengthRaw = readUInt32BE(sigData, at: slotOffset + 4)
      {
        let blobLength = Int(blobLengthRaw)
        guard blobLength > 8, slotOffset + blobLength <= sigData.count else { continue }
        let xmlData = sigData.subdata(in: (slotOffset + 8)..<(slotOffset + blobLength))
        if let dict = try? PropertyListSerialization.propertyList(
          from: xmlData, options: [], format: nil
        ) as? [String: Any] {
          return extractEntitlements(from: dict)
        }
      }
    }
    return nil
  }

  private static func extractEntitlements(from dict: [String: Any]) -> BinaryEntitlements {
    let appGroups = (dict["com.apple.security.application-groups"] as? [String] ?? [])
      .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
      .filter { !$0.isEmpty }
    let keychainGroups = (dict["keychain-access-groups"] as? [String] ?? [])
      .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
      .filter { !$0.isEmpty }
    let appID = (dict["application-identifier"] as? String)?
      .trimmingCharacters(in: .whitespacesAndNewlines)
    let teamID = (dict["com.apple.developer.team-identifier"] as? String)?
      .trimmingCharacters(in: .whitespacesAndNewlines)
    return BinaryEntitlements(
      applicationGroups: appGroups,
      keychainAccessGroups: keychainGroups,
      applicationIdentifier: appID?.isEmpty == false ? appID : nil,
      teamIdentifier: teamID?.isEmpty == false ? teamID : nil
    )
  }

  private static func readUInt32LE(_ data: Data, at offset: Int) -> UInt32? {
    guard offset >= 0, offset + 4 <= data.count else { return nil }
    return UInt32(data[offset])
      | (UInt32(data[offset + 1]) << 8)
      | (UInt32(data[offset + 2]) << 16)
      | (UInt32(data[offset + 3]) << 24)
  }

  private static func readUInt32BE(_ data: Data, at offset: Int) -> UInt32? {
    guard offset >= 0, offset + 4 <= data.count else { return nil }
    return (UInt32(data[offset]) << 24)
      | (UInt32(data[offset + 1]) << 16)
      | (UInt32(data[offset + 2]) << 8)
      | UInt32(data[offset + 3])
  }

  private static func readUInt64BE(_ data: Data, at offset: Int) -> UInt64? {
    guard let hi = readUInt32BE(data, at: offset), let lo = readUInt32BE(data, at: offset + 4) else {
      return nil
    }
    return (UInt64(hi) << 32) | UInt64(lo)
  }
}

private final class CurrentEntitlementsCache: @unchecked Sendable {
  private let lock = NSLock()
  private var cached: BinaryEntitlements?

  func get(_ compute: () -> BinaryEntitlements) -> BinaryEntitlements {
    lock.lock()
    defer { lock.unlock() }
    if let cached { return cached }
    let value = compute()
    cached = value
    return value
  }
}
