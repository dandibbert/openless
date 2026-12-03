import Foundation

public enum ModeBCloudASRProvider: String, Codable, Equatable, Sendable {
  case soniox
  case volcengine

  public var displayTitle: String {
    switch self {
    case .soniox: "Soniox"
    case .volcengine: "Seed-ASR"
    }
  }
}

public struct ModeBCloudASRConfig: Codable, Equatable, Sendable {
  public var version: Int
  public var provider: ModeBCloudASRProvider
  public var endpoint: String
  public var model: String
  public var apiKey: String
  public var languageHints: [String]
  public var volcengineService: String
  public var volcengineAuthMode: String
  public var volcengineAppID: String
  public var volcengineResourceID: String
  public var updatedAt: Date

  public init(
    version: Int = 1,
    provider: ModeBCloudASRProvider,
    endpoint: String,
    model: String,
    apiKey: String,
    languageHints: [String] = [],
    volcengineService: String = "standard",
    volcengineAuthMode: String = "api_key",
    volcengineAppID: String = "",
    volcengineResourceID: String = "",
    updatedAt: Date = Date()
  ) {
    self.version = version
    self.provider = provider
    self.endpoint = endpoint
    self.model = model
    self.apiKey = apiKey
    self.languageHints = languageHints
    self.volcengineService = volcengineService
    self.volcengineAuthMode = volcengineAuthMode
    self.volcengineAppID = volcengineAppID
    self.volcengineResourceID = volcengineResourceID
    self.updatedAt = updatedAt
  }

  public var isConfigured: Bool {
    let trimmedKey = apiKey.trimmingCharacters(in: .whitespacesAndNewlines)
    switch provider {
    case .soniox:
      return !trimmedKey.isEmpty
    case .volcengine:
      let effectiveMode = (volcengineService == "agent_plan") ? "api_key" : volcengineAuthMode
      if effectiveMode == "app_id_token" {
        return !volcengineAppID.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && !trimmedKey.isEmpty
      }
      return !trimmedKey.isEmpty
    }
  }
}

public struct ModeBHistoryEntry: Codable, Equatable, Sendable, Identifiable {
  public let id: UUID
  public let createdAt: String
  public let activityDate: String
  public let text: String
  public let durationMs: UInt64
  public let asrMs: UInt64
  public let dictionaryEntryCount: UInt32
  public let asrProvider: String
  public let asrModel: String

  public init(
    id: UUID = UUID(),
    createdAt: String,
    activityDate: String,
    text: String,
    durationMs: UInt64,
    asrMs: UInt64,
    dictionaryEntryCount: UInt32,
    asrProvider: String,
    asrModel: String
  ) {
    self.id = id
    self.createdAt = createdAt
    self.activityDate = activityDate
    self.text = text
    self.durationMs = durationMs
    self.asrMs = asrMs
    self.dictionaryEntryCount = dictionaryEntryCount
    self.asrProvider = asrProvider
    self.asrModel = asrModel
  }

  public static func makeTimestampStrings(for date: Date = Date()) -> (createdAt: String, activityDate: String) {
    let iso = ISO8601DateFormatter()
    iso.formatOptions = [.withInternetDateTime]
    iso.timeZone = TimeZone(secondsFromGMT: 0)

    let cal = Calendar(identifier: .gregorian)
    let comps = cal.dateComponents([.year, .month, .day], from: date)
    let activity = String(
      format: "%04d-%02d-%02d",
      comps.year ?? 1970,
      comps.month ?? 1,
      comps.day ?? 1
    )
    return (iso.string(from: date), activity)
  }
}

public enum CloudASRProtocolError: Error, LocalizedError, Equatable, Sendable {
  case missingCredentials
  case invalidEndpoint(String)
  case invalidHeaderValue
  case serializationFailed
  case serverError(String)
  case timeout(String)
  case connectionFailed(String)
  case noFinalResult

  public var errorDescription: String? {
    switch self {
    case .missingCredentials: "语音识别凭据未配置完整，请在 OpenLess 开发者设置中检查。"
    case .invalidEndpoint(let value): "语音识别服务地址无效：\(value)"
    case .invalidHeaderValue: "语音识别 API Key 格式无效。"
    case .serializationFailed: "语音识别请求编码失败。"
    case .serverError(let message): message
    case .timeout(let message): message
    case .connectionFailed(let message): message
    case .noFinalResult: "未收到完整的语音识别结果，请重试。"
    }
  }
}

// MARK: - Soniox Streaming Protocol

public enum SonioxProtocol: Sendable {
  public static let defaultEndpoint = "wss://stt-rt.soniox.com/transcribe-websocket"
  public static let defaultModel = "stt-rt-v5"

  public struct ResponseUpdate: Equatable, Sendable {
    public let finalTokensText: String
    public let nonFinalTokensText: String
    public let finished: Bool
    public let errorMessage: String?

    public init(
      finalTokensText: String = "",
      nonFinalTokensText: String = "",
      finished: Bool = false,
      errorMessage: String? = nil
    ) {
      self.finalTokensText = finalTokensText
      self.nonFinalTokensText = nonFinalTokensText
      self.finished = finished
      self.errorMessage = errorMessage
    }
  }

  public static func normalizedEndpoint(_ raw: String) -> String {
    let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !trimmed.isEmpty,
      let url = URL(string: trimmed),
      let scheme = url.scheme?.lowercased(),
      scheme == "wss" || scheme == "ws"
    else {
      return defaultEndpoint
    }
    return trimmed
  }

  public static func normalizedModel(_ raw: String) -> String {
    let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
    return trimmed.isEmpty ? defaultModel : trimmed
  }

  public static func buildConnectRequest(endpoint: String, apiKey: String) throws -> URLRequest {
    let trimmedKey = apiKey.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !trimmedKey.isEmpty else { throw CloudASRProtocolError.missingCredentials }
    guard !trimmedKey.contains(where: { $0 == "\r" || $0 == "\n" }) else {
      throw CloudASRProtocolError.invalidHeaderValue
    }
    let resolved = normalizedEndpoint(endpoint)
    guard let url = URL(string: resolved),
      let scheme = url.scheme?.lowercased(),
      scheme == "wss" || scheme == "ws",
      url.host != nil
    else {
      throw CloudASRProtocolError.invalidEndpoint(endpoint)
    }
    var request = URLRequest(url: url, timeoutInterval: 10)
    request.setValue("Bearer \(trimmedKey)", forHTTPHeaderField: "Authorization")
    return request
  }

  public static func buildConfigJSON(model: String, terms: [String], languageHints: [String]) throws -> String {
    var config: [String: Any] = [
      "model": normalizedModel(model),
      "audio_format": "pcm_s16le",
      "sample_rate": 16_000,
      "num_channels": 1,
      "enable_endpoint_detection": true,
    ]

    var dedupedHints: [String] = []
    for hint in languageHints {
      let trimmed = hint.trimmingCharacters(in: .whitespacesAndNewlines)
      guard !trimmed.isEmpty, !dedupedHints.contains(trimmed) else { continue }
      dedupedHints.append(trimmed)
    }
    if !dedupedHints.isEmpty {
      config["language_hints"] = dedupedHints
    }

    var dedupedTerms: [String] = []
    for term in terms {
      let trimmed = term.trimmingCharacters(in: .whitespacesAndNewlines)
      guard !trimmed.isEmpty, !dedupedTerms.contains(trimmed) else { continue }
      dedupedTerms.append(trimmed)
    }
    if !dedupedTerms.isEmpty {
      config["context"] = ["terms": dedupedTerms]
    }

    let data = try JSONSerialization.data(withJSONObject: config, options: [.sortedKeys])
    guard let json = String(data: data, encoding: .utf8) else {
      throw CloudASRProtocolError.serializationFailed
    }
    return json
  }

  public static func parseServerJSON(_ text: String) -> ResponseUpdate {
    guard let data = text.data(using: .utf8),
      let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any]
    else {
      return ResponseUpdate()
    }

    if let errorCode = json["error_code"], !(errorCode is NSNull) {
      let codeString = String(describing: errorCode)
      if !codeString.isEmpty {
        let message = (json["error_message"] as? String).flatMap {
          $0.isEmpty ? nil : $0
        } ?? "Soniox 服务返回错误（\(codeString)）"
        return ResponseUpdate(errorMessage: message)
      }
    }

    var finalText = ""
    var nonFinalText = ""
    if let tokens = json["tokens"] as? [[String: Any]] {
      for token in tokens {
        guard let tokenText = token["text"] as? String,
          !tokenText.isEmpty,
          tokenText != "<end>",
          tokenText != "<fin>"
        else { continue }
        let isFinal = (token["is_final"] as? Bool) ?? false
        if isFinal {
          finalText += tokenText
        } else {
          nonFinalText += tokenText
        }
      }
    }

    let finished = (json["finished"] as? Bool) ?? false
    return ResponseUpdate(
      finalTokensText: finalText,
      nonFinalTokensText: nonFinalText,
      finished: finished
    )
  }
}

// MARK: - Volcengine Seed-ASR Binary Streaming Protocol

public enum VolcengineProtocol: Sendable {
  public static let standardEndpoint = "wss://openspeech.bytedance.com/api/v3/sauc/bigmodel_async"
  public static let agentPlanEndpoint = "wss://openspeech.bytedance.com/api/v3/plan/sauc/bigmodel_async"
  public static let defaultResourceID = "volc.seedasr.sauc.duration"
  public static let hotwordCap = 80
  public static let targetChunkBytes = 6_400

  public enum MessageType: UInt8, Sendable {
    case fullClientRequest = 0b0001
    case audioOnlyRequest = 0b0010
    case fullServerResponse = 0b1001
    case errorMessage = 0b1111
  }

  public enum Flags: UInt8, Sendable {
    case none = 0b0000
    case positiveSequence = 0b0001
    case lastPacket = 0b0010
    case negativeSequence = 0b0011
  }

  public enum Serialization: UInt8, Sendable {
    case none = 0b0000
    case json = 0b0001
  }

  public enum ServerEvent: Equatable, Sendable {
    case transcript(text: String, isFinal: Bool)
    case sessionFinished
    case error(code: UInt32, message: String)
    case ignore
  }

  public static func resolvedEndpoint(for config: ModeBCloudASRConfig) -> String {
    let custom = config.endpoint.trimmingCharacters(in: .whitespacesAndNewlines)
    if !custom.isEmpty,
      let url = URL(string: custom),
      let scheme = url.scheme?.lowercased(),
      scheme == "wss" || scheme == "ws"
    {
      return custom
    }
    return config.volcengineService == "agent_plan" ? agentPlanEndpoint : standardEndpoint
  }

  public static func resolvedResourceID(_ raw: String) -> String {
    let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
    return trimmed.isEmpty ? defaultResourceID : trimmed
  }

  public static func buildConnectRequest(
    config: ModeBCloudASRConfig,
    connectID: String,
    requestID: String
  ) throws -> URLRequest {
    guard config.isConfigured else { throw CloudASRProtocolError.missingCredentials }
    let trimmedKey = config.apiKey.trimmingCharacters(in: .whitespacesAndNewlines)
    let trimmedAppID = config.volcengineAppID.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !trimmedKey.contains(where: { $0 == "\r" || $0 == "\n" }),
      !trimmedAppID.contains(where: { $0 == "\r" || $0 == "\n" })
    else {
      throw CloudASRProtocolError.invalidHeaderValue
    }

    let endpoint = resolvedEndpoint(for: config)
    guard let url = URL(string: endpoint), url.host != nil else {
      throw CloudASRProtocolError.invalidEndpoint(endpoint)
    }

    var request = URLRequest(url: url, timeoutInterval: 10)
    let effectiveMode = (config.volcengineService == "agent_plan") ? "api_key" : config.volcengineAuthMode
    if effectiveMode == "app_id_token" {
      request.setValue(trimmedAppID, forHTTPHeaderField: "X-Api-App-Key")
      request.setValue(trimmedKey, forHTTPHeaderField: "X-Api-Access-Key")
    } else {
      request.setValue(trimmedKey, forHTTPHeaderField: "X-Api-Key")
    }
    request.setValue(resolvedResourceID(config.volcengineResourceID), forHTTPHeaderField: "X-Api-Resource-Id")
    request.setValue(connectID, forHTTPHeaderField: "X-Api-Connect-Id")
    request.setValue(requestID, forHTTPHeaderField: "X-Api-Request-Id")
    request.setValue("-1", forHTTPHeaderField: "X-Api-Sequence")
    return request
  }

  public static func hotwordContextJSON(entries: [String]) -> String? {
    var seen: [String] = []
    for raw in entries {
      let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
      guard !trimmed.isEmpty else { continue }
      if seen.contains(where: { $0.caseInsensitiveCompare(trimmed) == .orderedSame }) {
        continue
      }
      seen.append(trimmed)
      if seen.count >= hotwordCap { break }
    }
    guard !seen.isEmpty else { return nil }
    let words = seen.map { ["word": $0] }
    guard let data = try? JSONSerialization.data(withJSONObject: ["hotwords": words], options: [.sortedKeys]),
      let string = String(data: data, encoding: .utf8)
    else {
      return nil
    }
    return string
  }

  public static func buildFirstFramePayload(connectID: String, hotwords: [String]) throws -> Data {
    var requestDict: [String: Any] = [
      "model_name": "bigmodel",
      "enable_itn": true,
      "enable_punc": true,
      "show_utterances": true,
      "enable_speaker_info": true,
    ]
    if let context = hotwordContextJSON(entries: hotwords) {
      requestDict["context"] = context
    }
    let body: [String: Any] = [
      "user": ["uid": connectID],
      "audio": [
        "format": "pcm",
        "rate": 16_000,
        "bits": 16,
        "channel": 1,
        "codec": "raw",
      ],
      "request": requestDict,
    ]
    return try JSONSerialization.data(withJSONObject: body, options: [.sortedKeys])
  }

  public static func buildFrame(
    messageType: MessageType,
    flags: Flags,
    serialization: Serialization,
    payload: Data,
    sequence: Int32?
  ) -> Data {
    var frame = Data(capacity: 12 + payload.count)
    frame.append(0x11)
    frame.append((messageType.rawValue << 4) | flags.rawValue)
    frame.append((serialization.rawValue << 4) | 0x00)
    frame.append(0x00)

    if flags == .positiveSequence || flags == .negativeSequence, let sequence {
      var be = sequence.bigEndian
      withUnsafeBytes(of: &be) { frame.append(contentsOf: $0) }
    }

    var size = UInt32(payload.count).bigEndian
    withUnsafeBytes(of: &size) { frame.append(contentsOf: $0) }
    frame.append(payload)
    return frame
  }

  public static func parseServerFrame(_ data: Data) -> ServerEvent {
    let bytes = [UInt8](data)
    guard bytes.count >= 8 else { return .ignore }

    if bytes[1] == 0x94 {
      let eventCode = readUInt32(bytes, offset: 4)
      if eventCode == 152 {
        return .sessionFinished
      }
    }

    let headerSize = Int(bytes[0] & 0x0F) * 4
    guard headerSize >= 4, bytes.count >= headerSize + 4 else { return .ignore }
    let messageTypeRaw = (bytes[1] >> 4) & 0x0F
    let flagsRaw = bytes[1] & 0x0F
    let compression = bytes[2] & 0x0F
    guard compression == 0 else { return .ignore }

    var offset = headerSize
    var sequence: Int32?
    if flagsRaw == Flags.positiveSequence.rawValue || flagsRaw == Flags.negativeSequence.rawValue {
      guard let seq = readInt32(bytes, offset: offset) else { return .ignore }
      sequence = seq
      offset += 4
    }

    if messageTypeRaw == MessageType.errorMessage.rawValue {
      guard let code = readUInt32(bytes, offset: offset),
        let msgLen = readUInt32(bytes, offset: offset + 4).map(Int.init)
      else { return .ignore }
      offset += 8
      guard bytes.count >= offset + msgLen else { return .ignore }
      let payload = Data(bytes[offset..<(offset + msgLen)])
      let detail = String(data: payload, encoding: .utf8) ?? ""
      let msg = detail.isEmpty ? "Seed-ASR 返回错误（\(code)）" : "Seed-ASR 返回错误（\(code)）：\(detail)"
      return .error(code: code, message: msg)
    }

    guard messageTypeRaw == MessageType.fullServerResponse.rawValue else { return .ignore }
    guard let payloadLen = readUInt32(bytes, offset: offset).map(Int.init) else { return .ignore }
    offset += 4
    guard bytes.count >= offset + payloadLen else { return .ignore }
    let payload = Data(bytes[offset..<(offset + payloadLen)])

    guard let root = try? JSONSerialization.jsonObject(with: payload) as? [String: Any],
      let result = normalizedResult(from: root)
    else {
      return .ignore
    }

    let isFinal = flagsRaw == Flags.lastPacket.rawValue
      || flagsRaw == Flags.negativeSequence.rawValue
      || (sequence ?? 0) < 0

    var text = (result["text"] as? String) ?? ""
    if let utterances = result["utterances"] as? [[String: Any]], !utterances.isEmpty {
      var speakerDurations: [String: Int] = [:]
      for u in utterances {
        if let speaker = u["speaker"] as? String,
          let start = (u["start_time"] as? NSNumber)?.intValue,
          let end = (u["end_time"] as? NSNumber)?.intValue
        {
          speakerDurations[speaker, default: 0] += max(0, end - start)
        }
      }
      let primarySpeaker = speakerDurations.max(by: { $0.value < $1.value })?.key
      let pieces: [String] = utterances.compactMap { u in
        if let primarySpeaker, let speaker = u["speaker"] as? String, speaker != primarySpeaker {
          return nil
        }
        return u["text"] as? String
      }
      if !pieces.isEmpty {
        text = pieces.joined()
      }
    }

    return .transcript(text: text, isFinal: isFinal)
  }

  private static func normalizedResult(from root: [String: Any]) -> [String: Any]? {
    if let obj = root["result"] as? [String: Any] {
      return obj
    }
    if let arr = root["result"] as? [[String: Any]], let first = arr.first {
      return first
    }
    if root["text"] is String {
      return root
    }
    return nil
  }

  private static func readUInt32(_ bytes: [UInt8], offset: Int) -> UInt32? {
    guard bytes.count >= offset + 4 else { return nil }
    return (UInt32(bytes[offset]) << 24)
      | (UInt32(bytes[offset + 1]) << 16)
      | (UInt32(bytes[offset + 2]) << 8)
      | UInt32(bytes[offset + 3])
  }

  private static func readInt32(_ bytes: [UInt8], offset: Int) -> Int32? {
    guard let unsigned = readUInt32(bytes, offset: offset) else { return nil }
    return Int32(bitPattern: unsigned)
  }
}
