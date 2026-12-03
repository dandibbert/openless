import Foundation
import OpenLessShared

@MainActor
enum KeyboardCloudASRRecognizerFactory {
  static func make(
    config: ModeBCloudASRConfig,
    terms: [String]
  ) -> (any KeyboardAudioRecognizer, provider: String, model: String, termCount: UInt32) {
    let cleanedTerms = terms
      .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
      .filter { !$0.isEmpty }
    switch config.provider {
    case .soniox:
      let model = SonioxProtocol.normalizedModel(config.model)
      let recognizer = SonioxWebSocketRecognizer(config: config, terms: cleanedTerms)
      return (recognizer, "soniox", model, UInt32(min(cleanedTerms.count, Int(UInt32.max))))
    case .volcengine:
      let model = config.model.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        ? VolcengineProtocol.resolvedResourceID(config.volcengineResourceID)
        : config.model.trimmingCharacters(in: .whitespacesAndNewlines)
      let recognizer = VolcengineSeedASRRecognizer(config: config, hotwords: cleanedTerms)
      return (recognizer, "volcengine", model, UInt32(min(cleanedTerms.count, VolcengineProtocol.hotwordCap)))
    }
  }
}

// MARK: - Serialized FIFO WebSocket Transport Helper

@MainActor
private final class WebSocketSendQueue {
  private var queue: [URLSessionWebSocketTask.Message] = []
  private var draining = false
  private var drainWaiters: [CheckedContinuation<Void, any Error>] = []
  private var failedError: (any Error)?

  func enqueue(_ message: URLSessionWebSocketTask.Message, on task: URLSessionWebSocketTask, onError: @escaping @MainActor (any Error) -> Void) {
    guard failedError == nil else { return }
    queue.append(message)
    guard !draining else { return }
    draining = true
    Task { @MainActor [weak self, weak task] in
      guard let self else { return }
      while !self.queue.isEmpty {
        guard let task, self.failedError == nil else { break }
        let next = self.queue.removeFirst()
        do {
          try await task.send(next)
        } catch {
          self.failedError = error
          self.queue.removeAll(keepingCapacity: false)
          self.draining = false
          self.resumeWaiters(throwing: error)
          onError(error)
          return
        }
      }
      self.draining = false
      self.resumeWaiters()
    }
  }

  func flush() async throws {
    if let failedError { throw failedError }
    guard draining || !queue.isEmpty else { return }
    try await withCheckedThrowingContinuation { continuation in
      drainWaiters.append(continuation)
    }
  }

  func reset() {
    queue.removeAll(keepingCapacity: false)
    draining = false
    failedError = nil
    resumeWaiters(throwing: CancellationError())
  }

  private func resumeWaiters(throwing error: (any Error)? = nil) {
    let waiters = drainWaiters
    drainWaiters.removeAll(keepingCapacity: false)
    for waiter in waiters {
      if let error {
        waiter.resume(throwing: error)
      } else {
        waiter.resume()
      }
    }
  }
}

// MARK: - Soniox WebSocket Recognizer

@MainActor
final class SonioxWebSocketRecognizer: KeyboardAudioRecognizer {
  private let config: ModeBCloudASRConfig
  private let terms: [String]
  private let sendQueue = WebSocketSendQueue()

  private var session: URLSession?
  private var task: URLSessionWebSocketTask?
  private var receiveTask: Task<Void, Never>?
  private var onPartial: (@MainActor (String) -> Void)?
  private var onFailure: (@MainActor (String) -> Void)?

  private var pendingAudio = Data()
  private var audioScratch = Data()
  private var configSent = false
  private var finishRequested = false
  private var terminated = false
  private var finalText = ""
  private var latestNonFinal = ""
  private var finishContinuation: CheckedContinuation<String, any Error>?
  private var timeoutTask: Task<Void, Never>?

  private static let targetChunkBytes = 6_400

  init(config: ModeBCloudASRConfig, terms: [String]) {
    self.config = config
    self.terms = terms
  }

  func start(
    localeIdentifier _: String,
    onPartial: @escaping @MainActor (String) -> Void,
    onFailure: @escaping @MainActor (String) -> Void
  ) async throws {
    await cancel()

    self.onPartial = onPartial
    self.onFailure = onFailure
    pendingAudio.removeAll(keepingCapacity: false)
    audioScratch.removeAll(keepingCapacity: false)
    configSent = false
    finishRequested = false
    terminated = false
    finalText = ""
    latestNonFinal = ""

    let request = try SonioxProtocol.buildConnectRequest(
      endpoint: config.endpoint,
      apiKey: config.apiKey
    )
    let configJSON = try SonioxProtocol.buildConfigJSON(
      model: config.model,
      terms: terms,
      languageHints: config.languageHints
    )

    let session = URLSession(configuration: .ephemeral)
    let task = session.webSocketTask(with: request)
    self.session = session
    self.task = task
    task.resume()

    receiveTask = Task { @MainActor [weak self] in
      await self?.runReceiveLoop(task: task)
    }

    do {
      try await task.send(.string(configJSON))
      guard !terminated, self.task === task else { return }
      configSent = true
      if !pendingAudio.isEmpty {
        let buffered = pendingAudio
        pendingAudio.removeAll(keepingCapacity: false)
        enqueueAndFlushPCM(buffered)
      }
    } catch {
      let err = CloudASRProtocolError.connectionFailed("Soniox 连接失败：\(error.localizedDescription)")
      terminateWithError(err, notifyFailure: false)
      throw err
    }
  }

  func appendPCM(_ data: Data) {
    guard !terminated, !finishRequested, !data.isEmpty else { return }
    guard configSent else {
      pendingAudio.append(data)
      return
    }
    enqueueAndFlushPCM(data)
  }

  func finish() async throws -> String {
    guard !terminated else {
      let fallback = combinedTranscript()
      if !fallback.isEmpty { return fallback }
      throw CloudASRProtocolError.noFinalResult
    }
    guard let task else {
      throw CloudASRProtocolError.noFinalResult
    }

    finishRequested = true
    if !pendingAudio.isEmpty {
      audioScratch.append(pendingAudio)
      pendingAudio.removeAll(keepingCapacity: false)
    }
    if !audioScratch.isEmpty {
      let tail = audioScratch
      audioScratch.removeAll(keepingCapacity: false)
      sendQueue.enqueue(.data(tail), on: task) { [weak self] error in
        self?.terminateWithError(
          CloudASRProtocolError.connectionFailed("Soniox 发送音频失败：\(error.localizedDescription)"),
          notifyFailure: false
        )
      }
    }
    sendQueue.enqueue(.string(""), on: task) { [weak self] error in
      self?.terminateWithError(
        CloudASRProtocolError.connectionFailed("Soniox 结束会话失败：\(error.localizedDescription)"),
        notifyFailure: false
      )
    }
    do {
      try await sendQueue.flush()
    } catch {
      if !terminated {
        let wrapped = CloudASRProtocolError.connectionFailed(error.localizedDescription)
        terminateWithError(wrapped, notifyFailure: false)
        throw wrapped
      }
      let fallback = combinedTranscript()
      if !fallback.isEmpty { return fallback }
      throw error
    }

    if terminated {
      return combinedTranscript()
    }

    return try await withCheckedThrowingContinuation { continuation in
      finishContinuation = continuation
      timeoutTask?.cancel()
      timeoutTask = Task { @MainActor [weak self] in
        do { try await Task.sleep(for: .seconds(12)) } catch { return }
        guard let self, !self.terminated else { return }
        let fallback = self.combinedTranscript()
        if !fallback.isEmpty {
          self.completeSuccess(fallback)
        } else {
          self.terminateWithError(
            CloudASRProtocolError.timeout("Soniox 等待识别结果超时，请重试。"),
            notifyFailure: false
          )
        }
      }
    }
  }

  func cancel() async {
    terminated = true
    timeoutTask?.cancel(); timeoutTask = nil
    receiveTask?.cancel(); receiveTask = nil
    sendQueue.reset()
    pendingAudio.removeAll(keepingCapacity: false)
    audioScratch.removeAll(keepingCapacity: false)
    onPartial = nil
    onFailure = nil
    if let continuation = finishContinuation {
      finishContinuation = nil
      continuation.resume(throwing: CancellationError())
    }
    task?.cancel(with: .goingAway, reason: nil)
    task = nil
    session?.invalidateAndCancel()
    session = nil
  }

  private func enqueueAndFlushPCM(_ data: Data) {
    guard let task else { return }
    audioScratch.append(data)
    while audioScratch.count >= Self.targetChunkBytes {
      let chunk = Data(audioScratch.prefix(Self.targetChunkBytes))
      audioScratch.removeFirst(Self.targetChunkBytes)
      sendQueue.enqueue(.data(chunk), on: task) { [weak self] error in
        guard let self else { return }
        self.terminateWithError(
          CloudASRProtocolError.connectionFailed("Soniox 发送音频失败：\(error.localizedDescription)"),
          notifyFailure: !self.finishRequested
        )
      }
    }
  }

  private func runReceiveLoop(task: URLSessionWebSocketTask) async {
    while !Task.isCancelled && !terminated && self.task === task {
      do {
        let message = try await task.receive()
        guard !terminated, self.task === task else { return }
        switch message {
        case .string(let text):
          let update = SonioxProtocol.parseServerJSON(text)
          if let err = update.errorMessage {
            terminateWithError(CloudASRProtocolError.serverError(err), notifyFailure: !finishRequested)
            return
          }
          if !update.finalTokensText.isEmpty {
            finalText += update.finalTokensText
          }
          latestNonFinal = update.nonFinalTokensText
          let preview = combinedTranscript()
          if !preview.isEmpty {
            onPartial?(preview)
          }
          if update.finished {
            completeSuccess(finalText.isEmpty ? preview : finalText)
            return
          }
        case .data:
          break
        @unknown default:
          break
        }
      } catch {
        guard !terminated, self.task === task else { return }
        if finishRequested {
          let fallback = combinedTranscript()
          if !fallback.isEmpty {
            completeSuccess(fallback)
          } else {
            terminateWithError(
              CloudASRProtocolError.connectionFailed("Soniox 连接中断：\(error.localizedDescription)"),
              notifyFailure: false
            )
          }
        } else {
          terminateWithError(
            CloudASRProtocolError.connectionFailed("Soniox 连接中断：\(error.localizedDescription)"),
            notifyFailure: true
          )
        }
        return
      }
    }
  }

  private func combinedTranscript() -> String {
    finalText + latestNonFinal
  }

  private func completeSuccess(_ text: String) {
    guard !terminated else { return }
    terminated = true
    timeoutTask?.cancel(); timeoutTask = nil
    receiveTask?.cancel(); receiveTask = nil
    sendQueue.reset()
    let continuation = finishContinuation
    finishContinuation = nil
    task?.cancel(with: .normalClosure, reason: nil)
    task = nil
    session?.invalidateAndCancel()
    session = nil
    continuation?.resume(returning: text.trimmingCharacters(in: .whitespacesAndNewlines))
  }

  private func terminateWithError(_ error: any Error, notifyFailure: Bool) {
    guard !terminated else { return }
    terminated = true
    timeoutTask?.cancel(); timeoutTask = nil
    receiveTask?.cancel(); receiveTask = nil
    sendQueue.reset()
    let continuation = finishContinuation
    finishContinuation = nil
    let failureCallback = onFailure
    onPartial = nil
    onFailure = nil
    task?.cancel(with: .goingAway, reason: nil)
    task = nil
    session?.invalidateAndCancel()
    session = nil
    if let continuation {
      continuation.resume(throwing: error)
    } else if notifyFailure {
      failureCallback?(error.localizedDescription)
    }
  }
}

// MARK: - Volcengine Seed-ASR WebSocket Recognizer

@MainActor
final class VolcengineSeedASRRecognizer: KeyboardAudioRecognizer {
  private let config: ModeBCloudASRConfig
  private let hotwords: [String]
  private let sendQueue = WebSocketSendQueue()

  private var session: URLSession?
  private var task: URLSessionWebSocketTask?
  private var receiveTask: Task<Void, Never>?
  private var onPartial: (@MainActor (String) -> Void)?
  private var onFailure: (@MainActor (String) -> Void)?

  private var pendingAudio = Data()
  private var audioScratch = Data()
  private var firstFrameSent = false
  private var nextSequence: Int32 = 2
  private var finalFrameSent = false
  private var sessionFinishedReceived = false
  private var terminated = false
  private var lastTranscript = ""
  private var finishContinuation: CheckedContinuation<String, any Error>?
  private var timeoutTask: Task<Void, Never>?

  init(config: ModeBCloudASRConfig, hotwords: [String]) {
    self.config = config
    self.hotwords = hotwords
  }

  func start(
    localeIdentifier _: String,
    onPartial: @escaping @MainActor (String) -> Void,
    onFailure: @escaping @MainActor (String) -> Void
  ) async throws {
    await cancel()

    self.onPartial = onPartial
    self.onFailure = onFailure
    pendingAudio.removeAll(keepingCapacity: false)
    audioScratch.removeAll(keepingCapacity: false)
    firstFrameSent = false
    nextSequence = 2
    finalFrameSent = false
    sessionFinishedReceived = false
    terminated = false
    lastTranscript = ""

    let connectID = UUID().uuidString
    let requestID = UUID().uuidString
    let request = try VolcengineProtocol.buildConnectRequest(
      config: config,
      connectID: connectID,
      requestID: requestID
    )
    let firstPayload = try VolcengineProtocol.buildFirstFramePayload(
      connectID: connectID,
      hotwords: hotwords
    )
    let firstFrame = VolcengineProtocol.buildFrame(
      messageType: .fullClientRequest,
      flags: .positiveSequence,
      serialization: .json,
      payload: firstPayload,
      sequence: 1
    )

    let session = URLSession(configuration: .ephemeral)
    let task = session.webSocketTask(with: request)
    self.session = session
    self.task = task
    task.resume()

    receiveTask = Task { @MainActor [weak self] in
      await self?.runReceiveLoop(task: task)
    }

    do {
      try await task.send(.data(firstFrame))
      guard !terminated, self.task === task else { return }
      firstFrameSent = true
      if !pendingAudio.isEmpty {
        let buffered = pendingAudio
        pendingAudio.removeAll(keepingCapacity: false)
        enqueueAndFlushPCM(buffered)
      }
    } catch {
      let err = CloudASRProtocolError.connectionFailed("Seed-ASR 连接失败：\(error.localizedDescription)")
      terminateWithError(err, notifyFailure: false)
      throw err
    }
  }

  func appendPCM(_ data: Data) {
    guard !terminated, !finalFrameSent, !data.isEmpty else { return }
    guard firstFrameSent else {
      pendingAudio.append(data)
      return
    }
    enqueueAndFlushPCM(data)
  }

  func finish() async throws -> String {
    guard !terminated else {
      if !lastTranscript.isEmpty { return lastTranscript }
      throw CloudASRProtocolError.noFinalResult
    }
    guard let task else {
      throw CloudASRProtocolError.noFinalResult
    }

    if !pendingAudio.isEmpty {
      audioScratch.append(pendingAudio)
      pendingAudio.removeAll(keepingCapacity: false)
    }

    while audioScratch.count > VolcengineProtocol.targetChunkBytes {
      let chunk = Data(audioScratch.prefix(VolcengineProtocol.targetChunkBytes))
      audioScratch.removeFirst(VolcengineProtocol.targetChunkBytes)
      let seq = allocatePositiveSequence()
      let frame = VolcengineProtocol.buildFrame(
        messageType: .audioOnlyRequest,
        flags: .positiveSequence,
        serialization: .none,
        payload: chunk,
        sequence: seq
      )
      sendQueue.enqueue(.data(frame), on: task) { [weak self] error in
        self?.terminateWithError(
          CloudASRProtocolError.connectionFailed("Seed-ASR 发送音频失败：\(error.localizedDescription)"),
          notifyFailure: false
        )
      }
    }

    let tail = audioScratch
    audioScratch.removeAll(keepingCapacity: false)
    let finalSeq = -allocatePositiveSequence()
    let lastFrame = VolcengineProtocol.buildFrame(
      messageType: .audioOnlyRequest,
      flags: .negativeSequence,
      serialization: .none,
      payload: tail,
      sequence: finalSeq
    )
    finalFrameSent = true
    sendQueue.enqueue(.data(lastFrame), on: task) { [weak self] error in
      self?.terminateWithError(
        CloudASRProtocolError.connectionFailed("Seed-ASR 结束会话失败：\(error.localizedDescription)"),
        notifyFailure: false
      )
    }
    do {
      try await sendQueue.flush()
    } catch {
      if !terminated {
        let wrapped = CloudASRProtocolError.connectionFailed(error.localizedDescription)
        terminateWithError(wrapped, notifyFailure: false)
        throw wrapped
      }
      if !lastTranscript.isEmpty { return lastTranscript }
      throw error
    }

    if sessionFinishedReceived && !lastTranscript.isEmpty {
      let text = lastTranscript
      completeSuccess(text)
      return text
    }

    if terminated {
      return lastTranscript
    }

    return try await withCheckedThrowingContinuation { continuation in
      finishContinuation = continuation
      timeoutTask?.cancel()
      timeoutTask = Task { @MainActor [weak self] in
        do { try await Task.sleep(for: .seconds(12)) } catch { return }
        guard let self, !self.terminated else { return }
        if !self.lastTranscript.isEmpty {
          self.completeSuccess(self.lastTranscript)
        } else {
          self.terminateWithError(
            CloudASRProtocolError.timeout("Seed-ASR 等待识别结果超时，请重试。"),
            notifyFailure: false
          )
        }
      }
    }
  }

  func cancel() async {
    terminated = true
    timeoutTask?.cancel(); timeoutTask = nil
    receiveTask?.cancel(); receiveTask = nil
    sendQueue.reset()
    pendingAudio.removeAll(keepingCapacity: false)
    audioScratch.removeAll(keepingCapacity: false)
    onPartial = nil
    onFailure = nil
    if let continuation = finishContinuation {
      finishContinuation = nil
      continuation.resume(throwing: CancellationError())
    }
    task?.cancel(with: .goingAway, reason: nil)
    task = nil
    session?.invalidateAndCancel()
    session = nil
  }

  private func allocatePositiveSequence() -> Int32 {
    let seq = nextSequence
    nextSequence &+= 1
    return seq
  }

  private func enqueueAndFlushPCM(_ data: Data) {
    guard let task else { return }
    audioScratch.append(data)
    while audioScratch.count >= VolcengineProtocol.targetChunkBytes {
      let chunk = Data(audioScratch.prefix(VolcengineProtocol.targetChunkBytes))
      audioScratch.removeFirst(VolcengineProtocol.targetChunkBytes)
      let seq = allocatePositiveSequence()
      let frame = VolcengineProtocol.buildFrame(
        messageType: .audioOnlyRequest,
        flags: .positiveSequence,
        serialization: .none,
        payload: chunk,
        sequence: seq
      )
      sendQueue.enqueue(.data(frame), on: task) { [weak self] error in
        guard let self else { return }
        self.terminateWithError(
          CloudASRProtocolError.connectionFailed("Seed-ASR 发送音频失败：\(error.localizedDescription)"),
          notifyFailure: !self.finalFrameSent
        )
      }
    }
  }

  private func runReceiveLoop(task: URLSessionWebSocketTask) async {
    while !Task.isCancelled && !terminated && self.task === task {
      do {
        let message = try await task.receive()
        guard !terminated, self.task === task else { return }
        guard case .data(let payload) = message else { continue }
        switch VolcengineProtocol.parseServerFrame(payload) {
        case .transcript(let text, let isFinal):
          if !text.isEmpty {
            lastTranscript = text
            onPartial?(text)
          }
          if isFinal {
            completeSuccess(text.isEmpty ? lastTranscript : text)
            return
          }
        case .sessionFinished:
          sessionFinishedReceived = true
          if finalFrameSent {
            completeSuccess(lastTranscript)
            return
          }
        case .error(_, let message):
          terminateWithError(CloudASRProtocolError.serverError(message), notifyFailure: !finalFrameSent)
          return
        case .ignore:
          break
        }
      } catch {
        guard !terminated, self.task === task else { return }
        if finalFrameSent && !lastTranscript.isEmpty {
          completeSuccess(lastTranscript)
        } else {
          terminateWithError(
            CloudASRProtocolError.connectionFailed("Seed-ASR 连接中断：\(error.localizedDescription)"),
            notifyFailure: !finalFrameSent
          )
        }
        return
      }
    }
  }

  private func completeSuccess(_ text: String) {
    guard !terminated else { return }
    terminated = true
    timeoutTask?.cancel(); timeoutTask = nil
    receiveTask?.cancel(); receiveTask = nil
    sendQueue.reset()
    let continuation = finishContinuation
    finishContinuation = nil
    task?.cancel(with: .normalClosure, reason: nil)
    task = nil
    session?.invalidateAndCancel()
    session = nil
    continuation?.resume(returning: text.trimmingCharacters(in: .whitespacesAndNewlines))
  }

  private func terminateWithError(_ error: any Error, notifyFailure: Bool) {
    guard !terminated else { return }
    terminated = true
    timeoutTask?.cancel(); timeoutTask = nil
    receiveTask?.cancel(); receiveTask = nil
    sendQueue.reset()
    let continuation = finishContinuation
    finishContinuation = nil
    let failureCallback = onFailure
    onPartial = nil
    onFailure = nil
    task?.cancel(with: .goingAway, reason: nil)
    task = nil
    session?.invalidateAndCancel()
    session = nil
    if let continuation {
      continuation.resume(throwing: error)
    } else if notifyFailure {
      failureCallback?(error.localizedDescription)
    }
  }
}
