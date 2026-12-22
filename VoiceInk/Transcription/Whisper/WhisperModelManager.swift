import Foundation
import os
import Zip
import SwiftUI
import Atomics

// MARK: - WhisperModelFile

struct WhisperModelFile: Identifiable {
    let id = UUID()
    let name: String
    let url: URL
    var coreMLEncoderURL: URL? // Path to the unzipped .mlmodelc directory
    var isCoreMLDownloaded: Bool { coreMLEncoderURL != nil }

    var downloadURL: String {
        // TASK-85: pinned commit, when the model is in the PC-012 catalogue.
        WhisperModelCatalog.pinned(filename: filename)?.downloadURL.absoluteString
            ?? "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/\(filename)"
    }

    var filename: String {
        "\(name).bin"
    }

    /// TASK-85: the file lives in the shared HF cache, and WhisperModels/ holds only an alias (symlink).
    var sharedCacheFile: PinnedHFFile? {
        guard HFHubCache.isSymlink(url) else { return nil }
        return WhisperModelCatalog.pinned(filename: filename)
    }

    var isInSharedCache: Bool { sharedCacheFile != nil }

    // Core ML related properties
    var coreMLZipDownloadURL: String? {
        // Only non-quantized models have Core ML versions
        guard !name.contains("q5") && !name.contains("q8") else { return nil }
        return "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/\(name)-encoder.mlmodelc.zip"
    }

    var coreMLEncoderDirectoryName: String? {
        guard coreMLZipDownloadURL != nil else { return nil }
        return "\(name)-encoder.mlmodelc"
    }
}

// MARK: - Private download task delegate

private class TaskDelegate: NSObject, URLSessionTaskDelegate {
    private let continuation: CheckedContinuation<Void, Never>
    private let finished = ManagedAtomic(false)

    init(_ continuation: CheckedContinuation<Void, Never>) {
        self.continuation = continuation
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        if finished.exchange(true, ordering: .acquiring) == false {
            continuation.resume()
        }
    }
}

// MARK: - WhisperModelManager

@MainActor
class WhisperModelManager: ObservableObject {
    @Published var availableModels: [WhisperModelFile] = []
    @Published var downloadProgress: [String: Double] = [:]
    @Published var whisperContext: WhisperContext?
    @Published var isModelLoaded = false
    @Published var loadedWhisperModel: WhisperModelFile?
    @Published var isModelLoading = false

    let modelsDirectory: URL
    /// TASK-85: shared Hugging Face cache (PC-012).
    let hfCache: HFHubCache
    let whisperPrompt = WhisperPrompt()
    private var reconcileTask: Task<Void, Never>?

    /// Called when a model is deleted, passing the model name.
    /// TranscriptionModelManager listens to clear currentTranscriptionModel if needed.
    var onModelDeleted: ((String) -> Void)?

    /// Called after a new model is added (downloaded or imported) so
    /// TranscriptionModelManager can rebuild allAvailableModels.
    var onModelsChanged: (() -> Void)?

    let logger = Logger(subsystem: "cc.sypianski.diktilo", category: "WhisperModelManager")

    init(modelsDirectory: URL, hfCache: HFHubCache = .default) {
        self.modelsDirectory = modelsDirectory
        self.hfCache = hfCache
    }

    // MARK: - Model Directory Management

    func createModelsDirectoryIfNeeded() {
        do {
            try FileManager.default.createDirectory(at: modelsDirectory, withIntermediateDirectories: true, attributes: nil)
        } catch {
            logError("Error creating models directory", error)
        }
    }

    /// List of models from WhisperModels/ (files and aliases to the HF cache). TASK-85: before listing it cleans up
    /// dangling aliases and adds already-verified models from the cache; then in the background it migrates old files
    /// and verifies (once) models downloaded by other programs.
    func loadAvailableModels() {
        Self.reconcileSharedCache(modelsDirectory: modelsDirectory, cache: hfCache, allowHashing: false)
        availableModels = scanModelsDirectory()
        scheduleSharedCacheReconcile()
    }

    private func scanModelsDirectory() -> [WhisperModelFile] {
        do {
            let fileURLs = try FileManager.default.contentsOfDirectory(at: modelsDirectory, includingPropertiesForKeys: nil)
            return fileURLs.compactMap { url in
                guard url.pathExtension == "bin", FileManager.default.fileExists(atPath: url.path) else { return nil }
                return WhisperModelFile(name: url.deletingPathExtension().lastPathComponent, url: url)
            }
        } catch {
            logError("Error loading available models", error)
            return []
        }
    }

    /// TASK-85: migration of WhisperModels/ -> HF cache and adoption of models from the cache, off the main thread.
    private func scheduleSharedCacheReconcile() {
        guard reconcileTask == nil else { return }
        let directory = modelsDirectory
        let cache = hfCache
        reconcileTask = Task { [weak self] in
            await Task.detached(priority: .utility) {
                WhisperModelManager.reconcileSharedCache(modelsDirectory: directory, cache: cache, allowHashing: true)
            }.value
            guard let self else { return }
            self.reconcileTask = nil
            let refreshed = self.scanModelsDirectory()
            if Set(refreshed.map(\.url.path)) != Set(self.availableModels.map(\.url.path)) {
                let previous = Dictionary(self.availableModels.map { ($0.url.path, $0) }, uniquingKeysWith: { a, _ in a })
                self.availableModels = refreshed.map { previous[$0.url.path] ?? $0 }
                self.onModelsChanged?()
            }
            // Same paths: migration replaces the file with an alias under the same URL, so the list is unchanged.
        }
    }

    /// TASK-85 (PC-012, „Migracja” (Migration) and „Odczyt” (Reading)): idempotent reconciliation of WhisperModels/ with the HF cache.
    /// - dangling alias (blob removed by another program) -> removed;
    /// - old ggml file of known size and checksum -> moved to blobs/, with an alias in its place;
    /// - model in the cache with no entry in WhisperModels/ -> alias (when the blob is verified).
    /// `allowHashing == false`: only the cheap steps (no SHA-256 computation), to be called at startup.
    nonisolated static func reconcileSharedCache(
        modelsDirectory: URL,
        cache: HFHubCache,
        allowHashing: Bool,
        files: [PinnedHFFile] = WhisperModelCatalog.all
    ) {
        let fm = FileManager.default
        let logger = Logger(subsystem: "cc.sypianski.diktilo", category: "WhisperModelManager")

        // 1. Dangling aliases.
        if let entries = try? fm.contentsOfDirectory(atPath: modelsDirectory.path) {
            for name in entries where name.hasSuffix(".bin") {
                let url = modelsDirectory.appendingPathComponent(name)
                if HFHubCache.isSymlink(url) && !fm.fileExists(atPath: url.path) {
                    try? fm.removeItem(at: url)
                }
            }
        }

        for file in files {
            let local = modelsDirectory.appendingPathComponent(file.filename)
            do {
                if HFHubCache.entryExists(local) {
                    // 2. Old file (not an alias) -> cache.
                    guard allowHashing, !HFHubCache.isSymlink(local) else { continue }
                    let outcome = try cache.migrateLegacyFile(at: local, as: file)
                    if outcome != .skipped {
                        logger.notice("Migrated \(file.filename, privacy: .public) to shared HF cache (\(String(describing: outcome), privacy: .public))")
                    }
                } else {
                    // 3. Model in the cache (Bernardino, hf CLI…) -> alias.
                    guard cache.blobHasExpectedSize(file) else { continue }
                    let verified = allowHashing
                        ? cache.verifiedBlobExists(file)
                        : cache.verification.isVerified(cache.blobURL(file))
                    guard verified else { continue }
                    let snapshot = try cache.ensureSnapshotLink(file)
                    try HFHubCache.replaceWithAlias(at: local, pointingTo: snapshot)
                }
            } catch {
                logger.error("Shared HF cache reconcile failed for \(file.filename, privacy: .public): \(error.localizedDescription, privacy: .public)")
            }
        }
    }

    // MARK: - Model Loading

    func loadModel(_ model: WhisperModelFile) async throws {
        guard whisperContext == nil else { return }

        isModelLoading = true
        defer { isModelLoading = false }

        do {
            whisperContext = try await WhisperContext.createContext(path: model.url.path)

            let currentPrompt = UserDefaults.standard.string(forKey: "TranscriptionPrompt") ?? whisperPrompt.transcriptionPrompt
            await whisperContext?.setPrompt(currentPrompt)

            isModelLoaded = true
            loadedWhisperModel = model
        } catch {
            throw VoiceInkEngineError.modelLoadFailed
        }
    }

    // MARK: - Model Download & Management

    private func downloadFileWithProgress(from url: URL, progressKey: String) async throws -> Data {
        let destinationURL = modelsDirectory.appendingPathComponent(UUID().uuidString)

        return try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Data, Error>) in
            let finished = ManagedAtomic(false)

            func finishOnce(_ result: Result<Data, Error>) {
                if finished.exchange(true, ordering: .acquiring) == false {
                    continuation.resume(with: result)
                }
            }

            let task = URLSession.shared.downloadTask(with: url) { tempURL, response, error in
                if let error = error {
                    finishOnce(.failure(error))
                    return
                }

                guard let httpResponse = response as? HTTPURLResponse,
                      (200...299).contains(httpResponse.statusCode),
                      let tempURL = tempURL else {
                    finishOnce(.failure(URLError(.badServerResponse)))
                    return
                }

                do {
                    try FileManager.default.moveItem(at: tempURL, to: destinationURL)
                    let data = try Data(contentsOf: destinationURL, options: .mappedIfSafe)
                    finishOnce(.success(data))
                    try? FileManager.default.removeItem(at: destinationURL)
                } catch {
                    finishOnce(.failure(error))
                }
            }

            task.resume()

            var lastUpdateTime = Date()
            var lastProgressValue: Double = 0

            let observation = task.progress.observe(\.fractionCompleted) { progress, _ in
                let currentTime = Date()
                let timeSinceLastUpdate = currentTime.timeIntervalSince(lastUpdateTime)
                let currentProgress = round(progress.fractionCompleted * 100) / 100

                if timeSinceLastUpdate >= 0.5 && abs(currentProgress - lastProgressValue) >= 0.01 {
                    lastUpdateTime = currentTime
                    lastProgressValue = currentProgress

                    DispatchQueue.main.async {
                        self.downloadProgress[progressKey] = currentProgress
                    }
                }
            }

            Task {
                await withTaskCancellationHandler {
                    observation.invalidate()
                    if finished.exchange(true, ordering: .acquiring) == false {
                        continuation.resume(throwing: CancellationError())
                    }
                } operation: {
                    await withCheckedContinuation { (_: CheckedContinuation<Void, Never>) in }
                }
            }
        }
    }

    func downloadModel(_ model: WhisperModel) async {
        guard let url = URL(string: model.downloadURL) else { return }
        await performModelDownload(model, url)
    }

    private func performModelDownload(_ model: WhisperModel, _ url: URL) async {
        do {
            // TASK-85: models from the PC-012 catalogue go to the shared HF cache; the rest use the old mode.
            var whisperModel: WhisperModelFile
            if let pinned = WhisperModelCatalog.pinned(filename: model.filename) {
                whisperModel = try await downloadPinnedModel(model, pinned)
            } else {
                whisperModel = try await downloadMainModel(model, from: url)
            }

            if let coreMLZipURL = whisperModel.coreMLZipDownloadURL,
               let coreMLURL = URL(string: coreMLZipURL) {
                whisperModel = try await downloadAndSetupCoreMLModel(for: whisperModel, from: coreMLURL)
            }

            availableModels.removeAll { $0.name == whisperModel.name }
            availableModels.append(whisperModel)
            self.downloadProgress.removeValue(forKey: model.name + "_main")

            onModelsChanged?()

            if shouldWarmup(model) {
                WhisperModelWarmupCoordinator.shared.scheduleWarmup(for: model, whisperModelManager: self)
            }
        } catch {
            handleModelDownloadError(model, error)
        }
    }

    /// TASK-85 (PC-012, „Zapis” (Writing)): lock `.locks/…/{sha}.lock`, download to `blobs/{sha}.incomplete`
    /// (resumable), SHA-256, rename, relative symlink in snapshots/, alias in WhisperModels/.
    private func downloadPinnedModel(_ model: WhisperModel, _ file: PinnedHFFile) async throws -> WhisperModelFile {
        let cache = hfCache
        let progressKey = model.name + "_main"
        try cache.ensureRootExists()

        let lock = try await HFFileLock.acquire(at: cache.lockURL(file)) {
            Task { @MainActor in
                NotificationManager.shared.showNotification(
                    title: String(localized: "Another program is downloading this model, waiting…"),
                    type: .info,
                    duration: 4.0
                )
            }
        }
        defer { lock.release() }

        // After taking the lock, check again — another program may have just downloaded it.
        let present = await Task.detached(priority: .userInitiated) { cache.verifiedBlobExists(file) }.value
        if !present {
            let downloader = HFBlobDownloader(destination: cache.incompleteURL(file), expectedSize: file.size) { [weak self] value in
                let rounded = (value * 100).rounded() / 100
                Task { @MainActor in self?.downloadProgress[progressKey] = rounded }
            }
            try await downloader.download(from: file.downloadURL)
            try await Task.detached(priority: .userInitiated) { try cache.finalizeIncomplete(file) }.value
        }

        let snapshot = try cache.ensureSnapshotLink(file)
        let alias = modelsDirectory.appendingPathComponent(file.filename)
        try HFHubCache.replaceWithAlias(at: alias, pointingTo: snapshot)
        return WhisperModelFile(name: model.name, url: alias)
    }

    private func downloadMainModel(_ model: WhisperModel, from url: URL) async throws -> WhisperModelFile {
        let progressKeyMain = model.name + "_main"
        let data = try await downloadFileWithProgress(from: url, progressKey: progressKeyMain)

        let destinationURL = modelsDirectory.appendingPathComponent(model.filename)
        try data.write(to: destinationURL)

        return WhisperModelFile(name: model.name, url: destinationURL)
    }

    private func downloadAndSetupCoreMLModel(for model: WhisperModelFile, from url: URL) async throws -> WhisperModelFile {
        let progressKeyCoreML = model.name + "_coreml"
        let coreMLData = try await downloadFileWithProgress(from: url, progressKey: progressKeyCoreML)

        let coreMLZipPath = modelsDirectory.appendingPathComponent("\(model.name)-encoder.mlmodelc.zip")
        try coreMLData.write(to: coreMLZipPath)

        return try await unzipAndSetupCoreMLModel(for: model, zipPath: coreMLZipPath, progressKey: progressKeyCoreML)
    }

    private func unzipAndSetupCoreMLModel(for model: WhisperModelFile, zipPath: URL, progressKey: String) async throws -> WhisperModelFile {
        let coreMLDestination = modelsDirectory.appendingPathComponent("\(model.name)-encoder.mlmodelc")

        try? FileManager.default.removeItem(at: coreMLDestination)
        try await unzipCoreMLFile(zipPath, to: modelsDirectory)
        return try verifyAndCleanupCoreMLFiles(model, coreMLDestination, zipPath, progressKey)
    }

    private func unzipCoreMLFile(_ zipPath: URL, to destination: URL) async throws {
        let finished = ManagedAtomic(false)

        return try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
            func finishOnce(_ result: Result<Void, Error>) {
                if finished.exchange(true, ordering: .acquiring) == false {
                    continuation.resume(with: result)
                }
            }

            do {
                try FileManager.default.createDirectory(at: destination, withIntermediateDirectories: true)
                try Zip.unzipFile(zipPath, destination: destination, overwrite: true, password: nil)
                finishOnce(.success(()))
            } catch {
                finishOnce(.failure(error))
            }
        }
    }

    private func verifyAndCleanupCoreMLFiles(_ model: WhisperModelFile, _ destination: URL, _ zipPath: URL, _ progressKey: String) throws -> WhisperModelFile {
        var model = model

        var isDirectory: ObjCBool = false
        guard FileManager.default.fileExists(atPath: destination.path, isDirectory: &isDirectory), isDirectory.boolValue else {
            try? FileManager.default.removeItem(at: zipPath)
            throw VoiceInkEngineError.unzipFailed
        }

        try? FileManager.default.removeItem(at: zipPath)
        model.coreMLEncoderURL = destination
        self.downloadProgress.removeValue(forKey: progressKey)

        return model
    }

    private func shouldWarmup(_ model: WhisperModel) -> Bool {
        !model.name.contains("q5") && !model.name.contains("q8")
    }

    private func handleModelDownloadError(_ model: WhisperModel, _ error: Error) {
        self.downloadProgress.removeValue(forKey: model.name + "_main")
        self.downloadProgress.removeValue(forKey: model.name + "_coreml")
        // TASK-85: a wrong SHA-256 checksum must not pass silently.
        if case HFCacheError.checksumMismatch = error {
            NotificationManager.shared.showNotification(
                title: String(localized: "Downloaded model failed the SHA-256 check"),
                type: .error,
                duration: 5.0
            )
        }
        logError("Model download failed: \(model.name)", error)
    }

    /// TASK-85: removes the model file; for a model in the shared cache — the alias, the symlink in snapshots/ and the blob.
    private func removeModelFiles(_ model: WhisperModelFile) throws {
        if let shared = model.sharedCacheFile {
            try FileManager.default.removeItem(at: model.url)
            try hfCache.delete(shared)
        } else {
            try FileManager.default.removeItem(at: model.url)
        }
    }

    func deleteModel(_ model: WhisperModelFile) async {
        do {
            try removeModelFiles(model)

            if let coreMLURL = model.coreMLEncoderURL {
                try? FileManager.default.removeItem(at: coreMLURL)
            } else {
                let coreMLDir = modelsDirectory.appendingPathComponent("\(model.name)-encoder.mlmodelc")
                if FileManager.default.fileExists(atPath: coreMLDir.path) {
                    try? FileManager.default.removeItem(at: coreMLDir)
                }
            }

            availableModels.removeAll { $0.id == model.id }

            // Notify TranscriptionModelManager to clear currentTranscriptionModel if it matches
            onModelDeleted?(model.name)
        } catch {
            logError("Error deleting model: \(model.name)", error)
        }
    }

    func unloadModel() {
        Task {
            await whisperContext?.releaseResources()
            whisperContext = nil
            isModelLoaded = false
        }
    }

    func clearDownloadedModels() async {
        for model in availableModels {
            do {
                try removeModelFiles(model)
            } catch {
                logError("Error deleting model during cleanup", error)
            }
        }
        availableModels.removeAll()
    }

    // MARK: - Resource Management

    /// Releases the WhisperContext and resets model-loaded state.
    /// Does NOT call serviceRegistry.cleanup() — that is VoiceInkEngine's responsibility.
    func cleanupResources() async {
        logger.notice("WhisperModelManager.cleanupResources: releasing whisper context")
        await whisperContext?.releaseResources()
        whisperContext = nil
        isModelLoaded = false
        logger.notice("WhisperModelManager.cleanupResources: completed")
    }

    // MARK: - Import Local Model

    func importWhisperModel(from sourceURL: URL) async {
        guard sourceURL.pathExtension.lowercased() == "bin" else { return }

        let baseName = sourceURL.deletingPathExtension().lastPathComponent
        let destinationURL = modelsDirectory.appendingPathComponent("\(baseName).bin")

        if FileManager.default.fileExists(atPath: destinationURL.path) {
            await NotificationManager.shared.showNotification(
                title: String(format: String(localized: "A model named %@.bin already exists"), baseName),
                type: .warning,
                duration: 4.0
            )
            return
        }

        do {
            try FileManager.default.createDirectory(at: modelsDirectory, withIntermediateDirectories: true)
            try FileManager.default.copyItem(at: sourceURL, to: destinationURL)

            let newWhisperModel = WhisperModelFile(name: baseName, url: destinationURL)
            availableModels.append(newWhisperModel)

            onModelsChanged?()

            await NotificationManager.shared.showNotification(
                title: String(format: String(localized: "Imported %@"), destinationURL.lastPathComponent),
                type: .success,
                duration: 3.0
            )
        } catch {
            logError("Failed to import local model", error)
            await NotificationManager.shared.showNotification(
                title: String(format: String(localized: "Failed to import model: %@"), error.localizedDescription),
                type: .error,
                duration: 5.0
            )
        }
    }

    // MARK: - Helpers

    private func logError(_ message: String, _ error: Error) {
        logger.error("❌ \(message, privacy: .public): \(error, privacy: .public)")
    }
}

// MARK: - WhisperModelProvider

extension WhisperModelManager: WhisperModelProvider {}

// MARK: - Download Progress View

struct DownloadProgressView: View {
    let modelName: String
    let downloadProgress: [String: Double]
    var isOptimizing = false

    @Environment(\.colorScheme) private var colorScheme

    private var mainProgress: Double {
        downloadProgress[modelName + "_main"] ?? 0
    }

    private var coreMLProgress: Double {
        supportsCoreML ? (downloadProgress[modelName + "_coreml"] ?? 0) : 0
    }

    private var supportsCoreML: Bool {
        !modelName.contains("q5") && !modelName.contains("q8")
    }

    private var totalProgress: Double {
        if isOptimizing {
            return 1
        }

        return supportsCoreML ? (mainProgress * 0.5) + (coreMLProgress * 0.5) : mainProgress
    }

    private var downloadPhase: String {
        if isOptimizing {
            return String(localized: "Optimizing model for your device")
        }

        if supportsCoreML && downloadProgress[modelName + "_coreml"] != nil {
            return String(format: String(localized: "Downloading Core ML Model for %@"), modelName)
        }
        return String(format: String(localized: "Downloading %@ Model"), modelName)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text(downloadPhase)
                    .lineLimit(1)

                Spacer()

                Text(totalProgress, format: .percent.precision(.fractionLength(0)))
                    .fontDesign(.monospaced)
            }
                .font(.system(size: 12, weight: .medium))
                .foregroundColor(Color(.secondaryLabelColor))

            GeometryReader { geometry in
                ZStack(alignment: .leading) {
                    RoundedRectangle(cornerRadius: 4)
                        .fill(AppTheme.Border.control.opacity(0.3))
                        .frame(height: 6)

                    RoundedRectangle(cornerRadius: 4)
                        .fill(AppTheme.Accent.primary)
                        .frame(width: max(0, min(geometry.size.width * totalProgress, geometry.size.width)), height: 6)
                }
            }
            .frame(height: 6)
        }
        .padding(.vertical, 4)
        .animation(.smooth, value: totalProgress)
    }
}
