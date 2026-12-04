import Foundation
import Testing
@testable import OpenLessShared

struct AppGroupResolutionTests {
  private let configured = "group.app.openless.ios"
  private let signedHost = "app.openless.ios.TESTTEAM01"

  @Test func resignedHostKeyboardAndControlUseTheSameMailbox() throws {
    let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    defer { try? FileManager.default.removeItem(at: directory) }
    let group = "group." + signedHost
    let roles: [(String, String?)] = [(signedHost, nil),
      (signedHost + ".keyboard", "com.apple.keyboard-service"),
      (signedHost + ".recording", "com.apple.widgetkit-extension")]
    let locations = try roles.map { id, point in
      try #require(AppGroupResolution.resolve(configured: configured, bundleIdentifier: id,
        extensionPoint: point, containerURL: { $0 == group ? directory : nil }))
    }
    #expect(locations.allSatisfy { $0.identifier == group && $0.directory == directory })
    let host = try Mailbox(url: locations[0].directory.appendingPathComponent("ipc/mailbox.sqlite"))
    try host.set("connected", for: "connection-probe")
    for location in locations.dropFirst() {
      let reader = try Mailbox(url: location.directory.appendingPathComponent("ipc/mailbox.sqlite"))
      #expect(try reader.value(String.self, for: "connection-probe") == "connected")
    }
    #expect(Set(locations.map { $0.identifier + ".commands.v2" }).count == 1)
    #expect(Set(locations.map { $0.identifier + ".state.v2" }).count == 1)
  }

  @Test func explicitAuthorizedGroupWinsForNormalXcodeSigning() {
    let location = AppGroupResolution.resolve(configured: "group.company.shared", bundleIdentifier: signedHost,
      extensionPoint: nil, containerURL: { URL(fileURLWithPath: "/tmp/" + $0) })
    #expect(location?.identifier == "group.company.shared")
    #expect(AppGroupResolution.candidates(configured: configured, bundleIdentifier: "app.openless.ios.keyboard",
      extensionPoint: "com.apple.keyboard-service") == [configured])
  }

  @Test func guessedNameNeverBypassesAnAbsentEntitlement() {
    let location = AppGroupResolution.resolve(configured: configured, bundleIdentifier: signedHost,
      extensionPoint: nil, containerURL: { _ in nil })
    #expect(location == nil)
  }

  @Test func unknownOrUnexpectedExtensionIDsDoNotChooseAnUnrelatedGroup() {
    for (id, point) in [(signedHost + ".other", "com.apple.keyboard-service"),
      (signedHost + ".keyboard", "unrecognized.extension")] {
      #expect(AppGroupResolution.candidates(configured: configured, bundleIdentifier: id,
        extensionPoint: point) == [configured])
    }
  }

  @Test func absentBundleIdentifierRetainsConfiguredGroup() {
    #expect(AppGroupResolution.candidates(configured: configured, bundleIdentifier: nil,
      extensionPoint: nil) == [configured])
  }

  @Test func lcsignEntitledGroupsResolveDeterministicallyAndShareMailbox() throws {
    let dir1 = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    let dir2 = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    defer {
      try? FileManager.default.removeItem(at: dir1)
      try? FileManager.default.removeItem(at: dir2)
    }
    let groups = [
      "group.a4cb01159be1f588.5",
      "group.a4cb01159be1f588.4",
      "group.a4cb01159be1f588.1",
      "group.a4cb01159be1f588.3",
      "group.a4cb01159be1f588.2",
      "group.*",
    ]
    let urls: [String: URL] = [
      "group.a4cb01159be1f588.1": dir1,
      "group.a4cb01159be1f588.2": dir2,
    ]
    let hostLoc = try #require(
      AppGroupResolution.resolve(
        configured: configured,
        bundleIdentifier: "com.custom.openless",
        extensionPoint: nil,
        entitledGroups: groups,
        containerURL: { urls[$0] }
      )
    )
    let kbLoc = try #require(
      AppGroupResolution.resolve(
        configured: configured,
        bundleIdentifier: "com.custom.keyboardext",
        extensionPoint: "com.apple.keyboard-service",
        entitledGroups: groups.reversed(),
        containerURL: { urls[$0] }
      )
    )
    #expect(hostLoc.identifier == "group.a4cb01159be1f588.1")
    #expect(kbLoc == hostLoc)

    let hostMailbox = try Mailbox(url: dir2.appendingPathComponent("ipc/mailbox.sqlite"))
    try hostMailbox.set("ok", for: "probe")
    let preferredExisting = try #require(
      AppGroupResolution.resolve(
        configured: configured,
        bundleIdentifier: "com.custom.keyboardext",
        extensionPoint: "com.apple.keyboard-service",
        entitledGroups: groups,
        containerURL: { urls[$0] }
      )
    )
    #expect(preferredExisting.identifier == "group.a4cb01159be1f588.2")
  }

  @Test func entitlementInspectorParsesMachOCodeSignatureAndMobileProvision() throws {
    let tempDir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: tempDir) }

    let xml = """
      <?xml version="1.0" encoding="UTF-8"?>
      <!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
      <plist version="1.0">
      <dict>
        <key>application-identifier</key>
        <string>7UF7825T7M.app.openless.ios</string>
        <key>com.apple.developer.team-identifier</key>
        <string>7UF7825T7M</string>
        <key>com.apple.security.application-groups</key>
        <array>
          <string>group.a4cb01159be1f588.1</string>
        </array>
        <key>keychain-access-groups</key>
        <array>
          <string>7UF7825T7M.*</string>
        </array>
      </dict>
      </plist>
      """
    let xmlData = Data(xml.utf8)

    // Minimal Mach-O 64-bit header (32 bytes) + LC_CODE_SIGNATURE (16 bytes) + CS_SuperBlob + CSSLOT_ENTITLEMENTS
    var blob = Data()
    func appendBE32(_ v: UInt32) {
      blob.append(UInt8((v >> 24) & 0xff))
      blob.append(UInt8((v >> 16) & 0xff))
      blob.append(UInt8((v >> 8) & 0xff))
      blob.append(UInt8(v & 0xff))
    }
    func appendLE32(_ d: inout Data, _ v: UInt32) {
      d.append(UInt8(v & 0xff))
      d.append(UInt8((v >> 8) & 0xff))
      d.append(UInt8((v >> 16) & 0xff))
      d.append(UInt8((v >> 24) & 0xff))
    }

    let entBlobLen = UInt32(8 + xmlData.count)
    let superBlobOffset: UInt32 = 12 + 8 // header + 1 index entry
    let totalSigLen = superBlobOffset + entBlobLen
    appendBE32(0xfade_0cc0) // CSMAGIC_EMBEDDED_SIGNATURE
    appendBE32(totalSigLen)
    appendBE32(1)           // 1 blob index
    appendBE32(5)           // CSSLOT_ENTITLEMENTS
    appendBE32(superBlobOffset)
    appendBE32(0xfade_7171) // CSMAGIC_EMBEDDED_ENTITLEMENTS
    appendBE32(entBlobLen)
    blob.append(xmlData)

    var machO = Data()
    let dataOff: UInt32 = 32 + 16
    appendLE32(&machO, 0xfeed_facf) // MH_MAGIC_64
    appendLE32(&machO, 0x0100_000c) // CPU_TYPE_ARM64
    appendLE32(&machO, 0)
    appendLE32(&machO, 2)           // MH_EXECUTE
    appendLE32(&machO, 1)           // ncmds = 1
    appendLE32(&machO, 16)          // sizeofcmds = 16
    appendLE32(&machO, 0)
    appendLE32(&machO, 0)
    appendLE32(&machO, 0x1d)        // LC_CODE_SIGNATURE
    appendLE32(&machO, 16)          // cmdsize
    appendLE32(&machO, dataOff)     // dataoff
    appendLE32(&machO, totalSigLen) // datasize
    machO.append(blob)

    let machOURL = tempDir.appendingPathComponent("TestBinary")
    try machO.write(to: machOURL)

    let parsedMachO = try #require(EntitlementInspector.parseMachOEntitlements(at: machOURL))
    #expect(parsedMachO.applicationGroups == ["group.a4cb01159be1f588.1"])
    #expect(parsedMachO.keychainAccessGroups == ["7UF7825T7M.*"])
    #expect(parsedMachO.teamPrefix == "7UF7825T7M.")

    let provision = Data([0x30, 0x82, 0x01, 0x00]) + Data("""
      <?xml version="1.0" encoding="UTF-8"?>
      <!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
      <plist version="1.0">
      <dict>
        <key>Entitlements</key>
        <dict>
          <key>com.apple.developer.team-identifier</key>
          <string>7UF7825T7M</string>
          <key>com.apple.security.application-groups</key>
          <array>
            <string>group.a4cb01159be1f588.5</string>
            <string>group.a4cb01159be1f588.1</string>
          </array>
        </dict>
      </dict>
      </plist>
      """.utf8) + Data([0x00, 0x01])
    let provURL = tempDir.appendingPathComponent("embedded.mobileprovision")
    try provision.write(to: provURL)

    let inspected = EntitlementInspector.inspect(executableURL: nil, mobileProvisionURL: provURL)
    #expect(inspected.applicationGroups == ["group.a4cb01159be1f588.5", "group.a4cb01159be1f588.1"])
    #expect(inspected.teamPrefix == "7UF7825T7M.")
  }
}
