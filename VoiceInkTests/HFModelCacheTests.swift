import Foundation
import CryptoKit
import Testing
@testable import Diktilo

// TASK-85 (PC-012): ścieżki, zapis, migracja i usuwanie we wspólnym cache HF — wyłącznie na
// katalogach tymczasowych i osobnej domenie UserDefaults (nigdy prawdziwe ~/.cache ani .standard).
@Suite(.serialized)
struct HFModelCacheTests {
    private let base: URL
    private let defaultsSuite: String
    private let cache: HFHubCache
    private let models: URL

    init() throws {
        base = FileManager.default.temporaryDirectory
            .appendingPathComponent("diktilo-hf-tests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: base, withIntermediateDirectories: true)
        defaultsSuite = "cc.sypianski.diktilo.tests.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: defaultsSuite)!
        cache = HFHubCache(root: base.appendingPathComponent("hub", isDirectory: true),
                           verification: HFVerificationStore(defaults: defaults))
        models = base.appendingPathComponent("WhisperModels", isDirectory: true)
        try FileManager.default.createDirectory(at: models, withIntermediateDirectories: true)
    }

    private func cleanup() {
        try? FileManager.default.removeItem(at: base)
        UserDefaults(suiteName: defaultsSuite)?.removePersistentDomain(forName: defaultsSuite)
    }

    private func fakeFile(_ content: Data, name: String = "ggml-test.bin") -> PinnedHFFile {
        let sha = SHA256.hash(data: content).map { String(format: "%02x", $0) }.joined()
        return PinnedHFFile(repo: "ggerganov/whisper.cpp",
                            commit: WhisperModelCatalog.commit,
                            filename: name,
                            size: Int64(content.count),
                            sha256: sha)
    }

    private func payload(_ seed: UInt8 = 7) -> Data {
        Data((0..<4096).map { UInt8(truncatingIfNeeded: Int($0) &* 31 &+ Int(seed)) })
    }

    // MARK: Katalog magazynu

    @Test func rootPrecedenceFollowsContract() {
        defer { cleanup() }
        let home = URL(fileURLWithPath: "/Users/x", isDirectory: true)
        #expect(HFHubCache.resolveRoot(environment: [:], home: home).path == "/Users/x/.cache/huggingface/hub")
        #expect(HFHubCache.resolveRoot(environment: ["XDG_CACHE_HOME": "/xdg"], home: home).path == "/xdg/huggingface/hub")
        #expect(HFHubCache.resolveRoot(environment: ["HF_HOME": "/hf", "XDG_CACHE_HOME": "/xdg"], home: home).path == "/hf/hub")
        #expect(HFHubCache.resolveRoot(environment: ["HF_HUB_CACHE": "/hub", "HF_HOME": "/hf"], home: home).path == "/hub")
        // Pusta zmienna się nie liczy.
        #expect(HFHubCache.resolveRoot(environment: ["HF_HUB_CACHE": "", "HF_HOME": "/hf"], home: home).path == "/hf/hub")
    }

    @Test func layoutPaths() {
        defer { cleanup() }
        let file = fakeFile(payload())
        let repo = cache.root.appendingPathComponent("models--ggerganov--whisper.cpp")
        #expect(cache.blobURL(file).path == repo.path + "/blobs/" + file.sha256)
        #expect(cache.incompleteURL(file).path == repo.path + "/blobs/" + file.sha256 + ".incomplete")
        #expect(cache.snapshotURL(file).path == repo.path + "/snapshots/\(WhisperModelCatalog.commit)/ggml-test.bin")
        #expect(cache.lockURL(file).path == cache.root.path + "/.locks/models--ggerganov--whisper.cpp/" + file.sha256 + ".lock")
        #expect(HFHubCache.relativeBlobTarget(for: file) == "../../blobs/" + file.sha256)
        let nested = PinnedHFFile(repo: "a/b", commit: file.commit, filename: "x/y/z.onnx", size: 1, sha256: file.sha256)
        #expect(HFHubCache.relativeBlobTarget(for: nested) == "../../../../blobs/" + file.sha256)
    }

    @Test func catalogIsPinnedWithSums() {
        defer { cleanup() }
        #expect(WhisperModelCatalog.commit == "5359861c739e955e79d9a303bcbc70fb988958b1")
        for file in WhisperModelCatalog.all {
            #expect(file.sha256.count == 64)
            #expect(file.downloadURL.absoluteString.contains("/resolve/\(WhisperModelCatalog.commit)/"))
        }
        #expect(WhisperModelCatalog.pinned(filename: "ggml-large-v3-turbo-q5_0.bin")?.sha256
                == "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2")
        #expect(WhisperModelCatalog.pinned(filename: "ggml-base.bin")?.size == 147_951_465)
    }

    // MARK: Zapis

    @Test func finalizeCreatesBlobAndRelativeSnapshotLink() throws {
        defer { cleanup() }
        let data = payload()
        let file = fakeFile(data)
        try cache.ensureRootExists()
        try FileManager.default.createDirectory(at: cache.incompleteURL(file).deletingLastPathComponent(), withIntermediateDirectories: true)
        try data.write(to: cache.incompleteURL(file))

        try cache.finalizeIncomplete(file)

        #expect(!HFHubCache.entryExists(cache.incompleteURL(file)))
        #expect(cache.blobHasExpectedSize(file))
        let target = try FileManager.default.destinationOfSymbolicLink(atPath: cache.snapshotURL(file).path)
        #expect(target == "../../blobs/" + file.sha256)
        #expect(try Data(contentsOf: cache.snapshotURL(file)) == data)
        #expect(cache.verification.isVerified(cache.blobURL(file)))
        #expect(FileManager.default.fileExists(atPath: cache.root.appendingPathComponent("CACHEDIR.TAG").path))
    }

    @Test func finalizeRejectsWrongChecksum() throws {
        defer { cleanup() }
        let file = fakeFile(payload(1))
        try FileManager.default.createDirectory(at: cache.incompleteURL(file).deletingLastPathComponent(), withIntermediateDirectories: true)
        try payload(2).write(to: cache.incompleteURL(file)) // ten sam rozmiar, inna treść

        #expect(throws: HFCacheError.self) { try cache.finalizeIncomplete(file) }
        #expect(!HFHubCache.entryExists(cache.incompleteURL(file)))
        #expect(!HFHubCache.entryExists(cache.blobURL(file)))
    }

    @Test func lockIsExclusive() throws {
        defer { cleanup() }
        let file = fakeFile(payload())
        let first = try HFFileLock.tryAcquire(at: cache.lockURL(file))
        #expect(first != nil)
        #expect(try HFFileLock.tryAcquire(at: cache.lockURL(file)) == nil)
        first?.release()
        #expect(try HFFileLock.tryAcquire(at: cache.lockURL(file)) != nil)
    }

    // MARK: Migracja

    @Test func migrationMovesLegacyFileAndLeavesAlias() throws {
        defer { cleanup() }
        let data = payload()
        let file = fakeFile(data)
        let legacy = models.appendingPathComponent(file.filename)
        try data.write(to: legacy)

        #expect(try cache.migrateLegacyFile(at: legacy, as: file) == .migrated)
        #expect(HFHubCache.isSymlink(legacy))
        #expect(try FileManager.default.destinationOfSymbolicLink(atPath: legacy.path) == cache.snapshotURL(file).path)
        #expect(try Data(contentsOf: legacy) == data)
        #expect(cache.blobHasExpectedSize(file))

        // Idempotentnie: drugi przebieg nic nie robi.
        #expect(try cache.migrateLegacyFile(at: legacy, as: file) == .skipped)
        #expect(try Data(contentsOf: legacy) == data)
    }

    @Test func migrationDropsLegacyCopyWhenBlobAlreadyPresent() throws {
        defer { cleanup() }
        let data = payload()
        let file = fakeFile(data)
        try FileManager.default.createDirectory(at: cache.blobURL(file).deletingLastPathComponent(), withIntermediateDirectories: true)
        try data.write(to: cache.blobURL(file)) // np. pobrane przez Bernardina
        let legacy = models.appendingPathComponent(file.filename)
        try data.write(to: legacy)

        #expect(try cache.migrateLegacyFile(at: legacy, as: file) == .alreadyInCache)
        #expect(HFHubCache.isSymlink(legacy))
        #expect(try Data(contentsOf: legacy) == data)
    }

    @Test func migrationLeavesMismatchedFileAlone() throws {
        defer { cleanup() }
        let file = fakeFile(payload(1))
        let legacy = models.appendingPathComponent(file.filename)
        try payload(2).write(to: legacy)

        #expect(try cache.migrateLegacyFile(at: legacy, as: file) == .skipped)
        #expect(!HFHubCache.isSymlink(legacy))
        #expect(try Data(contentsOf: legacy) == payload(2))
        #expect(!HFHubCache.entryExists(cache.blobURL(file)))
    }

    // MARK: Uzgadnianie WhisperModels/ z cache

    @Test func reconcileAdoptsForeignBlobOnlyAfterHashing() throws {
        defer { cleanup() }
        let data = payload()
        let file = fakeFile(data)
        try FileManager.default.createDirectory(at: cache.blobURL(file).deletingLastPathComponent(), withIntermediateDirectories: true)
        try data.write(to: cache.blobURL(file))
        let alias = models.appendingPathComponent(file.filename)

        // Tani przebieg (start apki): cudzy, niezweryfikowany blob jeszcze niewidoczny.
        WhisperModelManager.reconcileSharedCache(modelsDirectory: models, cache: cache, allowHashing: false, files: [file])
        #expect(!HFHubCache.entryExists(alias))

        // Przebieg w tle liczy SHA raz i tworzy alias + symlink w snapshots/.
        WhisperModelManager.reconcileSharedCache(modelsDirectory: models, cache: cache, allowHashing: true, files: [file])
        #expect(HFHubCache.isSymlink(alias))
        #expect(try Data(contentsOf: alias) == data)
        #expect(cache.verification.isVerified(cache.blobURL(file)))
    }

    @Test func reconcileIgnoresCorruptForeignBlob() throws {
        defer { cleanup() }
        let file = fakeFile(payload(1))
        try FileManager.default.createDirectory(at: cache.blobURL(file).deletingLastPathComponent(), withIntermediateDirectories: true)
        try payload(2).write(to: cache.blobURL(file))

        WhisperModelManager.reconcileSharedCache(modelsDirectory: models, cache: cache, allowHashing: true, files: [file])
        #expect(!HFHubCache.entryExists(models.appendingPathComponent(file.filename)))
        // Cudzego pliku nie kasujemy po cichu.
        #expect(HFHubCache.entryExists(cache.blobURL(file)))
    }

    @Test func reconcileRemovesDanglingAlias() throws {
        defer { cleanup() }
        let alias = models.appendingPathComponent("ggml-gone.bin")
        try FileManager.default.createSymbolicLink(atPath: alias.path, withDestinationPath: base.appendingPathComponent("nope").path)

        WhisperModelManager.reconcileSharedCache(modelsDirectory: models, cache: cache, allowHashing: false, files: [])
        #expect(!HFHubCache.entryExists(alias))
    }

    // MARK: Usuwanie

    @Test func deleteRemovesSnapshotBlobAndEmptyRepo() throws {
        defer { cleanup() }
        let data = payload()
        let file = fakeFile(data)
        let legacy = models.appendingPathComponent(file.filename)
        try data.write(to: legacy)
        _ = try cache.migrateLegacyFile(at: legacy, as: file)

        try cache.delete(file)

        #expect(!HFHubCache.entryExists(cache.snapshotURL(file)))
        #expect(!HFHubCache.entryExists(cache.blobURL(file)))
        #expect(!HFHubCache.entryExists(cache.repoDirectory(file)))
        // Alias w WhisperModels/ wisi — przy następnym uzgodnieniu znika.
        WhisperModelManager.reconcileSharedCache(modelsDirectory: models, cache: cache, allowHashing: false, files: [file])
        #expect(!HFHubCache.entryExists(legacy))
    }
}
