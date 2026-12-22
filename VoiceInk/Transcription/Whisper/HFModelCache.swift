import Foundation
import CryptoKit
import os

// TASK-85 (PC-012): Whisper ggml models in the shared Hugging Face cache, together with Bernardino
// (its PC-014/TASK-82), Diktilo Linux, `hf download` and llama.cpp. The contract (directory layout,
// locks, migration, deletion): diktilo/decyzje/PC-012-…md — this file must follow it exactly.
//
// Layout:
//   <cache>/models--ggerganov--whisper.cpp/blobs/{sha256}
//   <cache>/models--ggerganov--whisper.cpp/blobs/{sha256}.incomplete
//   <cache>/models--ggerganov--whisper.cpp/snapshots/{commit}/{file} -> ../../blobs/{sha256}
//   <cache>/.locks/models--ggerganov--whisper.cpp/{sha256}.lock
//
// In WhisperModels/ only the alias `{file}` -> snapshots/{commit}/{file} remains (plus the CoreML encoders),
// because whisper.cpp looks for the encoder `<model without .bin, without -qX_Y>-encoder.mlmodelc` next to the path
// it was given (without resolving symlinks). This way nothing from outside the HF repo ends up in snapshots/.

// MARK: - Pinned file from the HF repository

struct PinnedHFFile: Equatable, Sendable {
    let repo: String      // "org/repo"
    let commit: String    // 40 hex
    let filename: String  // may have subdirectories ("a/b.onnx")
    let size: Int64
    let sha256: String    // 64 hex, lowercase

    var downloadURL: URL {
        URL(string: "https://huggingface.co/\(repo)/resolve/\(commit)/\(filename)")!
    }
}

// MARK: - Catalogue of pinned Whisper models

/// TASK-85: ggml models from the Diktilo list, pinned to a commit of ggerganov/whisper.cpp.
/// The first five checksums come from the PC-012 table, the rest from the HF API
/// (`/api/models/ggerganov/whisper.cpp/tree/<commit>`, field `lfs.oid`) as of 2026-11-18.
enum WhisperModelCatalog {
    static let repo = "ggerganov/whisper.cpp"
    static let commit = "5359861c739e955e79d9a303bcbc70fb988958b1"

    private static let entries: [(String, Int64, String)] = [
        // PC-012 (shared with Bernardino)
        ("ggml-large-v3-turbo-q5_0.bin", 574_041_195, "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2"),
        ("ggml-large-v3-turbo.bin", 1_624_555_275, "1fc70f774d38eb169993ac391eea357ef47c88757ef72ee5943879b7e8e2bc69"),
        ("ggml-large-v3-q5_0.bin", 1_081_140_203, "d75795ecff3f83b5faa89d1900604ad8c780abd5739fae406de19f23ecd98ad1"),
        ("ggml-small.bin", 487_601_967, "1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b"),
        ("ggml-base.bin", 147_951_465, "60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe"),
        // HF API, same commit
        ("ggml-tiny.bin", 77_691_713, "be07e048e1e599ad46341c8d2a135645097a538221678b7acdd1b1919c6e1b21"),
        ("ggml-tiny.en.bin", 77_704_715, "921e4cf8686fdd993dcd081a5da5b6c365bfde1162e72b08d75ac75289920b1f"),
        ("ggml-base.en.bin", 147_964_211, "a03779c86df3323075f5e796cb2ce5029f00ec8869eee3fdfb897afe36c6d002"),
        ("ggml-large-v2.bin", 3_094_623_691, "9a423fe4d40c82774b6af34115b8b935f34152246eb19e80e376071d3f999487"),
        ("ggml-large-v3.bin", 3_095_033_483, "64d182b440b98d5203c4f9bd541544d84c605196c4f7b845dfa11fb23594d1e2"),
    ]

    static let all: [PinnedHFFile] = entries.map {
        PinnedHFFile(repo: repo, commit: commit, filename: $0.0, size: $0.1, sha256: $0.2)
    }

    static func pinned(filename: String) -> PinnedHFFile? {
        all.first { $0.filename == filename }
    }
}

// MARK: - Verification memory (path + size + mtime -> OK)

/// TASK-85: the full SHA-256 of a foreign blob is computed once; the result is remembered in the app's data.
final class HFVerificationStore: @unchecked Sendable {
    private let defaults: UserDefaults
    private let key: String
    private let lock = NSLock()

    init(defaults: UserDefaults = .standard, key: String = "HFHubCacheVerifiedBlobs") {
        self.defaults = defaults
        self.key = key
    }

    private func fingerprint(_ url: URL) -> String? {
        guard let attrs = try? FileManager.default.attributesOfItem(atPath: url.path),
              let size = (attrs[.size] as? NSNumber)?.int64Value,
              let mtime = attrs[.modificationDate] as? Date else { return nil }
        return "\(size):\(mtime.timeIntervalSince1970)"
    }

    func isVerified(_ url: URL) -> Bool {
        guard let fp = fingerprint(url) else { return false }
        lock.lock(); defer { lock.unlock() }
        return (defaults.dictionary(forKey: key) as? [String: String])?[url.path] == fp
    }

    func markVerified(_ url: URL) {
        guard let fp = fingerprint(url) else { return }
        lock.lock(); defer { lock.unlock() }
        var map = (defaults.dictionary(forKey: key) as? [String: String]) ?? [:]
        map[url.path] = fp
        defaults.set(map, forKey: key)
    }

    func forget(_ url: URL) {
        lock.lock(); defer { lock.unlock() }
        var map = (defaults.dictionary(forKey: key) as? [String: String]) ?? [:]
        map.removeValue(forKey: url.path)
        defaults.set(map, forKey: key)
    }
}

// MARK: - Lock (flock)

/// TASK-85: exclusive lock `.locks/models--…/{sha}.lock` held while a blob is written.
final class HFFileLock {
    private var fd: Int32

    private init(fd: Int32) { self.fd = fd }

    /// Tries to take the lock without waiting; `nil` when another process holds it.
    static func tryAcquire(at url: URL) throws -> HFFileLock? {
        try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        let fd = open(url.path, O_RDWR | O_CREAT, 0o644)
        guard fd >= 0 else { throw HFCacheError.lockFailed(errno) }
        if flock(fd, LOCK_EX | LOCK_NB) != 0 {
            let err = errno
            close(fd)
            if err == EWOULDBLOCK { return nil }
            throw HFCacheError.lockFailed(err)
        }
        return HFFileLock(fd: fd)
    }

    /// Waits (cancellably) for the lock; `onBusy` is called once when someone else holds it.
    static func acquire(at url: URL, onBusy: (() -> Void)? = nil) async throws -> HFFileLock {
        var notified = false
        while true {
            if let lock = try tryAcquire(at: url) { return lock }
            if !notified { notified = true; onBusy?() }
            try await Task.sleep(nanoseconds: 1_000_000_000)
        }
    }

    func release() {
        guard fd >= 0 else { return }
        flock(fd, LOCK_UN)
        close(fd)
        fd = -1
    }

    deinit { release() }
}

enum HFCacheError: Error, LocalizedError {
    case lockFailed(Int32)
    case checksumMismatch
    case sizeMismatch
    case badServerResponse(Int)

    var errorDescription: String? {
        switch self {
        case .lockFailed(let code): return "flock failed (\(code))"
        case .checksumMismatch: return String(localized: "Downloaded model failed the SHA-256 check")
        case .sizeMismatch: return "size mismatch"
        case .badServerResponse(let status): return "HTTP \(status)"
        }
    }
}

// MARK: - HF cache

struct HFHubCache: Sendable {
    let root: URL
    let verification: HFVerificationStore

    private static let logger = Logger(subsystem: "cc.sypianski.diktilo", category: "HFHubCache")

    init(root: URL, verification: HFVerificationStore = HFVerificationStore()) {
        self.root = root
        self.verification = verification
    }

    /// Storage directory per PC-012: HF_HUB_CACHE > HF_HOME/hub > XDG_CACHE_HOME/huggingface/hub >
    /// ~/.cache/huggingface/hub (also on macOS, not ~/Library/Caches).
    static func resolveRoot(
        environment: [String: String] = ProcessInfo.processInfo.environment,
        home: URL = FileManager.default.homeDirectoryForCurrentUser
    ) -> URL {
        func nonEmpty(_ key: String) -> String? {
            guard let value = environment[key], !value.isEmpty else { return nil }
            return (value as NSString).expandingTildeInPath
        }
        if let hub = nonEmpty("HF_HUB_CACHE") {
            return URL(fileURLWithPath: hub, isDirectory: true)
        }
        if let hfHome = nonEmpty("HF_HOME") {
            return URL(fileURLWithPath: hfHome, isDirectory: true).appendingPathComponent("hub", isDirectory: true)
        }
        if let xdg = nonEmpty("XDG_CACHE_HOME") {
            return URL(fileURLWithPath: xdg, isDirectory: true)
                .appendingPathComponent("huggingface", isDirectory: true)
                .appendingPathComponent("hub", isDirectory: true)
        }
        return home.appendingPathComponent(".cache", isDirectory: true)
            .appendingPathComponent("huggingface", isDirectory: true)
            .appendingPathComponent("hub", isDirectory: true)
    }

    static var `default`: HFHubCache { HFHubCache(root: resolveRoot()) }

    // MARK: Paths

    static func repoFolderName(_ repo: String) -> String {
        "models--" + repo.replacingOccurrences(of: "/", with: "--")
    }

    func repoDirectory(_ file: PinnedHFFile) -> URL {
        root.appendingPathComponent(Self.repoFolderName(file.repo), isDirectory: true)
    }

    func blobURL(_ file: PinnedHFFile) -> URL {
        repoDirectory(file).appendingPathComponent("blobs", isDirectory: true).appendingPathComponent(file.sha256)
    }

    func incompleteURL(_ file: PinnedHFFile) -> URL {
        repoDirectory(file).appendingPathComponent("blobs", isDirectory: true).appendingPathComponent(file.sha256 + ".incomplete")
    }

    func snapshotURL(_ file: PinnedHFFile) -> URL {
        repoDirectory(file).appendingPathComponent("snapshots", isDirectory: true)
            .appendingPathComponent(file.commit, isDirectory: true)
            .appendingPathComponent(file.filename)
    }

    func lockURL(_ file: PinnedHFFile) -> URL {
        root.appendingPathComponent(".locks", isDirectory: true)
            .appendingPathComponent(Self.repoFolderName(file.repo), isDirectory: true)
            .appendingPathComponent(file.sha256 + ".lock")
    }

    /// Relative symlink target in snapshots/: `../../blobs/{sha}` (+1 `../` per subdirectory of the file).
    static func relativeBlobTarget(for file: PinnedHFFile) -> String {
        let depth = file.filename.split(separator: "/").count - 1
        return String(repeating: "../", count: 2 + depth) + "blobs/" + file.sha256
    }

    // MARK: Reading

    func blobHasExpectedSize(_ file: PinnedHFFile) -> Bool {
        Self.fileSize(blobURL(file)) == file.size
    }

    /// The blob exists and has a matching checksum (from the verification memory or, once, recomputed).
    /// Wrong checksum: treat as missing, do not delete someone else's file (PC-012, „Odczyt” (Reading) item 2).
    func verifiedBlobExists(_ file: PinnedHFFile) -> Bool {
        let blob = blobURL(file)
        guard blobHasExpectedSize(file) else { return false }
        if verification.isVerified(blob) { return true }
        guard let digest = try? Self.sha256Hex(of: blob) else { return false }
        if digest == file.sha256 {
            verification.markVerified(blob)
            return true
        }
        Self.logger.error("Blob in shared cache has wrong SHA-256 for \(file.filename, privacy: .public); ignoring it")
        return false
    }

    // MARK: Writing

    func ensureRootExists() throws {
        let fm = FileManager.default
        try fm.createDirectory(at: root, withIntermediateDirectories: true)
        let tag = root.appendingPathComponent("CACHEDIR.TAG")
        if !fm.fileExists(atPath: tag.path) {
            // The same header as in huggingface_hub.
            let body = "Signature: 8a477f597d28d172789f06886806bc55\n"
                + "# This file is a cache directory tag created by huggingface_hub.\n"
                + "# For information about cache directory tags, see:\n#\thttps://bford.info/cachedir/\n"
            try? body.write(to: tag, atomically: true, encoding: .utf8)
        }
    }

    /// Creates (or fixes) the relative symlink `snapshots/{commit}/{file}` -> `../../blobs/{sha}`.
    @discardableResult
    func ensureSnapshotLink(_ file: PinnedHFFile) throws -> URL {
        let fm = FileManager.default
        let link = snapshotURL(file)
        let target = Self.relativeBlobTarget(for: file)
        try fm.createDirectory(at: link.deletingLastPathComponent(), withIntermediateDirectories: true)
        if let existing = try? fm.destinationOfSymbolicLink(atPath: link.path) {
            if existing == target { return link }
            try fm.removeItem(at: link)
        } else if Self.entryExists(link) {
            // A regular file (e.g. a copy on a system without symlinks) — leave it, it is not ours.
            return link
        }
        try fm.createSymbolicLink(atPath: link.path, withDestinationPath: target)
        return link
    }

    /// Finishes the download: checks the size and SHA-256 of `.incomplete`, then an atomic rename to the blob.
    /// On mismatch `.incomplete` is removed. Call under the lock.
    func finalizeIncomplete(_ file: PinnedHFFile) throws {
        let incomplete = incompleteURL(file)
        guard Self.fileSize(incomplete) == file.size else {
            try? FileManager.default.removeItem(at: incomplete)
            throw HFCacheError.sizeMismatch
        }
        guard try Self.sha256Hex(of: incomplete) == file.sha256 else {
            try? FileManager.default.removeItem(at: incomplete)
            throw HFCacheError.checksumMismatch
        }
        let blob = blobURL(file)
        if rename(incomplete.path, blob.path) != 0 {
            throw CocoaError(.fileWriteUnknown, userInfo: [NSUnderlyingErrorKey: POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO)])
        }
        verification.markVerified(blob)
        try ensureSnapshotLink(file)
    }

    // MARK: Migration from the old directory

    enum MigrationOutcome: Equatable {
        case migrated        // file moved (rename/copy) to blobs/
        case alreadyInCache  // blob was already there, old file removed
        case skipped         // not our case (no file, alias, wrong size/checksum)
    }

    /// TASK-85: moves `legacyFile` (the old WhisperModels/{file}) into the cache and leaves an alias -> snapshots/
    /// in its place. Idempotent: an alias (symlink) is skipped.
    /// Call off the main thread (computes SHA-256).
    func migrateLegacyFile(at legacyFile: URL, as file: PinnedHFFile) throws -> MigrationOutcome {
        let fm = FileManager.default
        guard Self.entryExists(legacyFile), !Self.isSymlink(legacyFile) else { return .skipped }
        guard Self.fileSize(legacyFile) == file.size else { return .skipped }

        try ensureRootExists()
        guard let lock = try HFFileLock.tryAcquire(at: lockURL(file)) else {
            // Another program is writing this blob right now — we will try on the next start.
            return .skipped
        }
        defer { lock.release() }

        let blob = blobURL(file)
        var outcome: MigrationOutcome
        if verifiedBlobExists(file) {
            outcome = .alreadyInCache
        } else {
            guard try Self.sha256Hex(of: legacyFile) == file.sha256 else {
                Self.logger.error("Legacy model \(file.filename, privacy: .public) has wrong SHA-256; left in place")
                return .skipped
            }
            try fm.createDirectory(at: blob.deletingLastPathComponent(), withIntermediateDirectories: true)
            if rename(legacyFile.path, blob.path) != 0 {
                guard errno == EXDEV else {
                    throw CocoaError(.fileWriteUnknown, userInfo: [NSUnderlyingErrorKey: POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO)])
                }
                // Another volume: copy via .incomplete, then rename (atomic within the cache).
                let incomplete = incompleteURL(file)
                try? fm.removeItem(at: incomplete)
                try fm.copyItem(at: legacyFile, to: incomplete)
                try finalizeIncomplete(file)
            }
            verification.markVerified(blob)
            outcome = .migrated
        }
        let snapshot = try ensureSnapshotLink(file)
        // The old file is removed only after success and immediately replaced with an alias.
        if Self.entryExists(legacyFile) && !Self.isSymlink(legacyFile) {
            try fm.removeItem(at: legacyFile)
        }
        try Self.replaceWithAlias(at: legacyFile, pointingTo: snapshot)
        return outcome
    }

    // MARK: Deletion

    /// Removes the symlink in snapshots/ and the blob (under the lock), cleans up empty directories.
    func delete(_ file: PinnedHFFile) throws {
        let fm = FileManager.default
        let lock = try HFFileLock.tryAcquire(at: lockURL(file))
        defer { lock?.release() }
        let snapshot = snapshotURL(file)
        if Self.entryExists(snapshot) { try fm.removeItem(at: snapshot) }
        let blob = blobURL(file)
        if Self.entryExists(blob) { try fm.removeItem(at: blob) }
        verification.forget(blob)
        Self.removeIfEmpty(snapshot.deletingLastPathComponent())                         // snapshots/{commit}
        Self.removeIfEmpty(snapshot.deletingLastPathComponent().deletingLastPathComponent()) // snapshots
        Self.removeIfEmpty(blob.deletingLastPathComponent())                             // blobs
        let repoDir = repoDirectory(file)
        let remaining = (try? fm.contentsOfDirectory(atPath: repoDir.path)) ?? []
        if remaining.allSatisfy({ $0 == "refs" || $0 == ".no_exist" }) {
            try? fm.removeItem(at: repoDir)
        }
    }

    // MARK: Helpers

    /// Alias in WhisperModels/: a symlink (absolute path) to snapshots/{commit}/{file}.
    static func replaceWithAlias(at alias: URL, pointingTo snapshot: URL) throws {
        let fm = FileManager.default
        if let existing = try? fm.destinationOfSymbolicLink(atPath: alias.path) {
            if existing == snapshot.path { return }
            try fm.removeItem(at: alias)
        } else if entryExists(alias) {
            try fm.removeItem(at: alias)
        }
        try fm.createDirectory(at: alias.deletingLastPathComponent(), withIntermediateDirectories: true)
        try fm.createSymbolicLink(atPath: alias.path, withDestinationPath: snapshot.path)
    }

    /// The entry exists (including a dangling symlink) — unlike `fileExists`, which follows the link.
    static func entryExists(_ url: URL) -> Bool {
        var st = stat()
        return lstat(url.path, &st) == 0
    }

    static func isSymlink(_ url: URL) -> Bool {
        var st = stat()
        return lstat(url.path, &st) == 0 && (st.st_mode & S_IFMT) == S_IFLNK
    }

    /// File size (following the symlink); `nil` when it does not exist.
    static func fileSize(_ url: URL) -> Int64? {
        var st = stat()
        guard stat(url.path, &st) == 0, (st.st_mode & S_IFMT) == S_IFREG else { return nil }
        return Int64(st.st_size)
    }

    static func removeIfEmpty(_ dir: URL) {
        if let items = try? FileManager.default.contentsOfDirectory(atPath: dir.path), items.isEmpty {
            try? FileManager.default.removeItem(at: dir)
        }
    }

    /// SHA-256 streamed (files up to ~3 GB), lowercase hex.
    static func sha256Hex(of url: URL) throws -> String {
        let handle = try FileHandle(forReadingFrom: url)
        defer { try? handle.close() }
        var hasher = SHA256()
        while true {
            let chunk: Data? = try autoreleasepool { try handle.read(upToCount: 8 * 1024 * 1024) }
            guard let chunk, !chunk.isEmpty else { break }
            hasher.update(data: chunk)
        }
        return hasher.finalize().map { String(format: "%02x", $0) }.joined()
    }
}

// MARK: - Download to blobs/{sha}.incomplete (resumable)

/// TASK-85: downloads the pinned file to `.incomplete`, appending from the current size (`Range`).
final class HFBlobDownloader: NSObject, URLSessionDataDelegate, @unchecked Sendable {
    private let destination: URL
    private let expectedSize: Int64
    private let onProgress: @Sendable (Double) -> Void
    private var handle: FileHandle?
    private var written: Int64 = 0
    private var rangeStart: Int64 = 0
    private var continuation: CheckedContinuation<Void, Error>?
    private var session: URLSession?
    private var task: URLSessionDataTask?
    private var lastReport = Date.distantPast
    private let stateLock = NSLock()

    init(destination: URL, expectedSize: Int64, onProgress: @escaping @Sendable (Double) -> Void) {
        self.destination = destination
        self.expectedSize = expectedSize
        self.onProgress = onProgress
    }

    func download(from url: URL) async throws {
        let fm = FileManager.default
        try fm.createDirectory(at: destination.deletingLastPathComponent(), withIntermediateDirectories: true)
        var existing = HFHubCache.fileSize(destination) ?? 0
        if existing > expectedSize {
            try? fm.removeItem(at: destination)
            existing = 0
        }
        if !fm.fileExists(atPath: destination.path) {
            fm.createFile(atPath: destination.path, contents: nil)
        }
        rangeStart = existing
        written = existing
        if existing == expectedSize { return }

        var request = URLRequest(url: url)
        if existing > 0 {
            request.setValue("bytes=\(existing)-", forHTTPHeaderField: "Range")
        }
        let session = URLSession(configuration: .default, delegate: self, delegateQueue: nil)
        self.session = session

        try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { (cont: CheckedContinuation<Void, Error>) in
                stateLock.lock()
                continuation = cont
                let task = session.dataTask(with: request)
                self.task = task
                stateLock.unlock()
                task.resume()
            }
        } onCancel: {
            stateLock.lock()
            let task = self.task
            stateLock.unlock()
            task?.cancel()
        }
    }

    private func finish(_ result: Result<Void, Error>) {
        stateLock.lock()
        let cont = continuation
        continuation = nil
        stateLock.unlock()
        try? handle?.close()
        handle = nil
        session?.finishTasksAndInvalidate()
        cont?.resume(with: result)
    }

    // HF redirects (CDN) must keep the Range header.
    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        var redirected = request
        if let range = task.originalRequest?.value(forHTTPHeaderField: "Range") {
            redirected.setValue(range, forHTTPHeaderField: "Range")
        }
        completionHandler(redirected)
    }

    func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive response: URLResponse,
                    completionHandler: @escaping (URLSession.ResponseDisposition) -> Void) {
        guard let http = response as? HTTPURLResponse else {
            completionHandler(.cancel)
            finish(.failure(URLError(.badServerResponse)))
            return
        }
        do {
            switch http.statusCode {
            case 206:
                let h = try FileHandle(forWritingTo: destination)
                try h.seek(toOffset: UInt64(rangeStart))
                try h.truncate(atOffset: UInt64(rangeStart))
                handle = h
            case 200:
                // The server ignored Range: start from zero.
                let h = try FileHandle(forWritingTo: destination)
                try h.truncate(atOffset: 0)
                written = 0
                handle = h
            default:
                completionHandler(.cancel)
                finish(.failure(HFCacheError.badServerResponse(http.statusCode)))
                return
            }
            completionHandler(.allow)
        } catch {
            completionHandler(.cancel)
            finish(.failure(error))
        }
    }

    func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive data: Data) {
        do {
            try handle?.write(contentsOf: data)
            written += Int64(data.count)
            let now = Date()
            if now.timeIntervalSince(lastReport) >= 0.5 {
                lastReport = now
                onProgress(min(1, Double(written) / Double(max(expectedSize, 1))))
            }
        } catch {
            dataTask.cancel()
            finish(.failure(error))
        }
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        if let error {
            finish(.failure((error as? URLError)?.code == .cancelled ? CancellationError() : error))
        } else {
            onProgress(1)
            finish(.success(()))
        }
    }
}
