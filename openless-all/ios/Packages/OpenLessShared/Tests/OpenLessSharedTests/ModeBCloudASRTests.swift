import Foundation
import Testing
@testable import OpenLessShared

@Suite("Mode B Cloud ASR Protocols & History Queue")
struct ModeBCloudASRTests {
  @Test("Soniox connect request sends Authorization Bearer header and validates inputs")
  func sonioxConnectRequest() throws {
    let req = try SonioxProtocol.buildConnectRequest(
      endpoint: "",
      apiKey: "  sk-soniox-123  "
    )
    #expect(req.url?.absoluteString == SonioxProtocol.defaultEndpoint)
    #expect(req.value(forHTTPHeaderField: "Authorization") == "Bearer sk-soniox-123")

    #expect(throws: CloudASRProtocolError.missingCredentials) {
      try SonioxProtocol.buildConnectRequest(endpoint: SonioxProtocol.defaultEndpoint, apiKey: "   ")
    }
    #expect(throws: CloudASRProtocolError.invalidHeaderValue) {
      try SonioxProtocol.buildConnectRequest(endpoint: SonioxProtocol.defaultEndpoint, apiKey: "bad\nkey")
    }
  }

  @Test("Soniox config JSON omits api_key and forwards context.terms and language_hints")
  func sonioxConfigJSON() throws {
    let jsonText = try SonioxProtocol.buildConfigJSON(
      model: "",
      terms: [" OpenLess ", "Soniox", "OpenLess", ""],
      languageHints: ["zh", "en", "zh"]
    )
    let obj = try JSONSerialization.jsonObject(with: Data(jsonText.utf8)) as? [String: Any]
    #expect(obj?["api_key"] == nil)
    #expect(obj?["model"] as? String == SonioxProtocol.defaultModel)
    #expect(obj?["sample_rate"] as? Int == 16_000)
    #expect(obj?["language_hints"] as? [String] == ["zh", "en"])
    let context = obj?["context"] as? [String: Any]
    #expect(context?["terms"] as? [String] == ["OpenLess", "Soniox"])
  }

  @Test("Soniox server JSON separates final, non-final, markers, and errors")
  func sonioxServerParse() {
    let update = SonioxProtocol.parseServerJSON("""
      {
        "tokens": [
          {"text": "你好", "is_final": true},
          {"text": "<end>", "is_final": true},
          {"text": "世界", "is_final": false}
        ],
        "finished": true
      }
      """)
    #expect(update.finalTokensText == "你好")
    #expect(update.nonFinalTokensText == "世界")
    #expect(update.finished == true)
    #expect(update.errorMessage == nil)

    let errUpdate = SonioxProtocol.parseServerJSON("""
      {"error_code": 401, "error_message": "Unauthorized"}
      """)
    #expect(errUpdate.errorMessage == "Unauthorized")
  }

  @Test("Volcengine Seed-ASR connect request sets auth headers per service and mode")
  func volcengineConnectHeaders() throws {
    let apiKeyConfig = ModeBCloudASRConfig(
      provider: .volcengine,
      endpoint: "",
      model: "bigmodel",
      apiKey: "volc-key",
      volcengineService: "agent_plan",
      volcengineAuthMode: "api_key",
      volcengineAppID: "",
      volcengineResourceID: ""
    )
    let req1 = try VolcengineProtocol.buildConnectRequest(
      config: apiKeyConfig,
      connectID: "conn-1",
      requestID: "req-1"
    )
    #expect(req1.url?.absoluteString == VolcengineProtocol.agentPlanEndpoint)
    #expect(req1.value(forHTTPHeaderField: "X-Api-Key") == "volc-key")
    #expect(req1.value(forHTTPHeaderField: "X-Api-App-Key") == nil)
    #expect(req1.value(forHTTPHeaderField: "X-Api-Resource-Id") == VolcengineProtocol.defaultResourceID)
    #expect(req1.value(forHTTPHeaderField: "X-Api-Connect-Id") == "conn-1")
    #expect(req1.value(forHTTPHeaderField: "X-Api-Request-Id") == "req-1")
    #expect(req1.value(forHTTPHeaderField: "X-Api-Sequence") == "-1")

    let appTokenConfig = ModeBCloudASRConfig(
      provider: .volcengine,
      endpoint: "",
      model: "bigmodel",
      apiKey: "access-tok",
      volcengineService: "standard",
      volcengineAuthMode: "app_id_token",
      volcengineAppID: "app-123",
      volcengineResourceID: "volc.bigasr.sauc.duration"
    )
    let req2 = try VolcengineProtocol.buildConnectRequest(
      config: appTokenConfig,
      connectID: "conn-2",
      requestID: "req-2"
    )
    #expect(req2.url?.absoluteString == VolcengineProtocol.standardEndpoint)
    #expect(req2.value(forHTTPHeaderField: "X-Api-App-Key") == "app-123")
    #expect(req2.value(forHTTPHeaderField: "X-Api-Access-Key") == "access-tok")
    #expect(req2.value(forHTTPHeaderField: "X-Api-Resource-Id") == "volc.bigasr.sauc.duration")
  }

  @Test("Volcengine hotwords deduplicate case-insensitively and cap at 80")
  func volcengineHotwords() throws {
    let entries = ["OpenLess", "openless", " "] + (1...100).map { "Word\($0)" }
    let payload = try VolcengineProtocol.buildFirstFramePayload(connectID: "u1", hotwords: entries)
    let root = try JSONSerialization.jsonObject(with: payload) as? [String: Any]
    let request = root?["request"] as? [String: Any]
    let contextStr = request?["context"] as? String
    #expect(contextStr != nil)
    let contextObj = try JSONSerialization.jsonObject(with: Data(contextStr!.utf8)) as? [String: Any]
    let words = contextObj?["hotwords"] as? [[String: String]]
    #expect(words?.count == VolcengineProtocol.hotwordCap)
    #expect(words?.first?["word"] == "OpenLess")
  }

  @Test("Volcengine binary frame parser handles final transcripts, speaker filter, and SessionFinished")
  func volcengineFrameParse() throws {
    let body = try JSONSerialization.data(withJSONObject: [
      "result": [
        "text": "干扰人声主说话人",
        "utterances": [
          ["speaker": "s1", "start_time": 0, "end_time": 3000, "text": "主说话人"],
          ["speaker": "s2", "start_time": 3100, "end_time": 3400, "text": "旁人"],
        ],
      ]
    ])
    let frame = VolcengineProtocol.buildFrame(
      messageType: .fullServerResponse,
      flags: .negativeSequence,
      serialization: .json,
      payload: body,
      sequence: -4
    )
    let event = VolcengineProtocol.parseServerFrame(frame)
    #expect(event == .transcript(text: "主说话人", isFinal: true))

    var sessionFinished = Data([0x11, 0x94, 0x10, 0x00, 0x00, 0x00, 0x00, 152])
    sessionFinished.append(contentsOf: [0, 0, 0, 0])
    #expect(VolcengineProtocol.parseServerFrame(sessionFinished) == .sessionFinished)
  }

  @Test("Mailbox atomic Mode B history queue preserves order, bounds size, and acknowledges IDs")
  func mailboxModeBHistoryQueue() throws {
    let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
    try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: dir) }

    let mailbox = try Mailbox(url: dir.appendingPathComponent("mailbox.sqlite"))
    let e1 = ModeBHistoryEntry(
      createdAt: "2026-12-03T07:00:00Z",
      activityDate: "2026-12-03",
      text: "第一句",
      durationMs: 1200,
      asrMs: 1200,
      dictionaryEntryCount: 5,
      asrProvider: "soniox",
      asrModel: "stt-rt-v5"
    )
    let e2 = ModeBHistoryEntry(
      createdAt: "2026-12-03T07:01:00Z",
      activityDate: "2026-12-03",
      text: "第二句",
      durationMs: 1400,
      asrMs: 1400,
      dictionaryEntryCount: 5,
      asrProvider: "volcengine",
      asrModel: "volc.seedasr.sauc.duration"
    )
    try mailbox.enqueueModeBHistory(e1, maxCount: 2)
    try mailbox.enqueueModeBHistory(e1, maxCount: 2)
    try mailbox.enqueueModeBHistory(e2, maxCount: 2)

    let peeked = try mailbox.peekModeBHistory()
    #expect(peeked == [e1, e2])

    try mailbox.ackModeBHistory(ids: [e1.id])
    #expect(try mailbox.peekModeBHistory() == [e2])
  }

  @Test("Mode B cloud ASR storage falls back to shared App Group Mailbox when Keychain entitlement is unavailable")
  func modeBStorageFallbackMailbox() throws {
    let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
    try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: dir) }

    let mailbox = try Mailbox(url: dir.appendingPathComponent("mailbox.sqlite"))
    let config = ModeBCloudASRConfig(
      provider: .soniox,
      endpoint: "",
      model: "stt-rt-v5",
      apiKey: "sk-soniox-fallback",
      languageHints: ["zh", "en"],
      volcengineService: "standard",
      volcengineAuthMode: "api_key",
      volcengineAppID: "",
      volcengineResourceID: ""
    )

    try ModeBCloudASRKeychain.save(config, appGroupIdentifier: "", fallbackMailbox: mailbox)
    let loaded = try ModeBCloudASRKeychain.load(appGroupIdentifier: "", fallbackMailbox: mailbox)
    #expect(loaded == config)

    try ModeBCloudASRKeychain.save(nil, appGroupIdentifier: "", fallbackMailbox: mailbox)
    let cleared = try ModeBCloudASRKeychain.load(appGroupIdentifier: "", fallbackMailbox: mailbox)
    #expect(cleared == nil)
  }
}
