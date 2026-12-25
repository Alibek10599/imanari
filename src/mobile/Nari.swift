import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
#if canImport(CryptoKit)
import CryptoKit
#endif

public struct NariError: Error, Equatable, Sendable {
    public let status: Int
    public let code: String
    public let message: String
    public let field: String?

    public init(status: Int, code: String, message: String, field: String? = nil) {
        self.status = status
        self.code = code
        self.message = message
        self.field = field
    }

    public var isOffline: Bool { code == "NETWORK" }
    public var needsUpdate: Bool { code == "CLIENT_TOO_OLD" }
    public var needsSignIn: Bool { status == 401 }

    var holdsQueue: Bool {
        isOffline || needsSignIn || needsUpdate || code == "CLIENT_TOO_NEW" || status == 429 || status >= 500
    }
}

public protocol NariStore: Sendable {
    func read(_ key: String) -> Data?
    func write(_ key: String, _ value: Data?)
}

public final class MemoryStore: NariStore, @unchecked Sendable {
    private let lock = NSLock()
    private var values: [String: Data] = [:]

    public init() {}

    public func read(_ key: String) -> Data? {
        lock.lock()
        defer { lock.unlock() }
        return values[key]
    }

    public func write(_ key: String, _ value: Data?) {
        lock.lock()
        defer { lock.unlock() }
        values[key] = value
    }
}

public final class FileStore: NariStore, @unchecked Sendable {
    private let directory: URL

    public init(directory: URL) {
        self.directory = directory
    }

    private func file(_ key: String) -> URL {
        directory.appendingPathComponent("nari-" + key + ".json")
    }

    public func read(_ key: String) -> Data? {
        try? Data(contentsOf: file(key))
    }

    public func write(_ key: String, _ value: Data?) {
        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        if let value {
            try? value.write(to: file(key), options: .atomic)
        } else {
            try? FileManager.default.removeItem(at: file(key))
        }
    }
}

public struct OfflinePolicy: Sendable {
    public let maxQueued: Int
    public let maxAgeSeconds: Int

    public init(maxQueued: Int, maxAgeSeconds: Int) {
        self.maxQueued = maxQueued
        self.maxAgeSeconds = maxAgeSeconds
    }
}

public struct NariConfig: Sendable {
    public let baseURL: URL
    public let app: String
    public let contractVersion: Int
    public let identity: String
    public let scheme: String
    public let offline: [String: OfflinePolicy]
    public let cache: [String: Int]

    public init(
        baseURL: URL,
        app: String,
        contractVersion: Int,
        identity: String,
        scheme: String,
        offline: [String: OfflinePolicy],
        cache: [String: Int] = [:]
    ) {
        self.baseURL = baseURL
        self.app = app
        self.contractVersion = contractVersion
        self.identity = identity
        self.scheme = scheme
        self.offline = offline
        self.cache = cache
    }
}

public struct NariUser: Codable, Equatable, Sendable {
    public let id: String
    public let label: String
}

public struct QueuedCall: Codable, Equatable, Sendable, Identifiable {
    public let action: String
    public let input: Data
    public let key: String
    public let queuedAt: Date
    public let user: String

    public var id: String { key }
}

public struct DroppedCall: Sendable {
    public let call: QueuedCall
    public let error: NariError
}

public struct FlushReport: Sendable {
    public var sent = 0
    public var dropped: [DroppedCall] = []
    public var expired: [QueuedCall] = []
    public var remaining = 0
    public var stopped: NariError?
}

public enum Sent<T: Sendable>: Sendable {
    case done(T)
    case queued

    public var isQueued: Bool {
        if case .queued = self { return true }
        return false
    }
}

public struct Page<T: Decodable & Sendable>: Decodable, Sendable {
    public let items: [T]
    public let next_cursor: String?
    public var stale = false

    private enum CodingKeys: String, CodingKey {
        case items, next_cursor
    }
}

private struct Envelope<T: Decodable>: Decodable {
    let data: T
}

private struct Failure: Decodable {
    struct Body: Decodable {
        let code: String
        let message: String
        let field: String?
    }

    let error: Body
}

private struct Anything: Decodable, Sendable {
    init(from decoder: Decoder) throws {}
}

private struct SessionBody: Decodable {
    struct User: Decodable {
        let id: String
        let label: String
        let csrf: String
    }

    let user: User?
}

public actor NariClient {
    public nonisolated let config: NariConfig
    private let store: NariStore
    private let http: URLSession
    private var session: Stored?
    private var queue: [QueuedCall]
    private var retryKeys: [String: String] = [:]
    private var flushing = false

    private struct CachedPage: Codable {
        var user: String
        var input: Data
        var response: Data
        var at: Date
    }

    private struct Stored: Codable {
        var cookie: String
        var csrf: String
        var user: NariUser
    }

    public init(config: NariConfig, store: NariStore, http: URLSession? = nil) {
        self.config = config
        self.store = store
        if let http {
            self.http = http
        } else {
            let c = URLSessionConfiguration.ephemeral
            c.httpShouldSetCookies = false
            c.httpCookieAcceptPolicy = .never
            c.timeoutIntervalForRequest = 15
            self.http = URLSession(configuration: c)
        }
        session = store.read("session").flatMap { try? JSONDecoder().decode(Stored.self, from: $0) }
        queue = store.read("queue").flatMap { try? JSONDecoder().decode([QueuedCall].self, from: $0) } ?? []
    }

    public var user: NariUser? { session?.user }

    public var pending: [QueuedCall] { queue }

    public static func encode(_ input: [String: Any]) throws -> Data {
        try JSONSerialization.data(withJSONObject: input, options: [.sortedKeys])
    }

    private func remember(_ value: Stored?) {
        session = value
        store.write("session", value.flatMap { try? JSONEncoder().encode($0) })
    }

    private func saveQueue() {
        store.write("queue", try? JSONEncoder().encode(queue))
    }

    private func request(
        _ method: String,
        _ path: String,
        body: Data?,
        key: String? = nil
    ) async throws -> (Data, HTTPURLResponse) {
        var base = config.baseURL.absoluteString
        while base.hasSuffix("/") { base.removeLast() }
        guard let url = URL(string: base + path) else {
            throw NariError(status: 0, code: "NETWORK", message: "The server address is not valid.")
        }
        var r = URLRequest(url: url)
        r.httpMethod = method
        r.setValue(String(config.contractVersion), forHTTPHeaderField: "X-Nari-Contract")
        if let body {
            r.httpBody = body
            r.setValue("application/json", forHTTPHeaderField: "Content-Type")
        }
        if let s = session {
            r.setValue("nari_session=" + s.cookie, forHTTPHeaderField: "Cookie")
            r.setValue(s.csrf, forHTTPHeaderField: "X-Nari-CSRF")
        }
        if let key {
            r.setValue(key, forHTTPHeaderField: "Idempotency-Key")
        }
        do {
            let (data, response) = try await http.data(for: r)
            guard let h = response as? HTTPURLResponse else {
                throw NariError(status: 0, code: "NETWORK", message: "No connection to the server.")
            }
            return (data, h)
        } catch let e as NariError {
            throw e
        } catch {
            throw NariError(status: 0, code: "NETWORK", message: "No connection to the server.")
        }
    }

    private func decode<T: Decodable>(_ data: Data, _ h: HTTPURLResponse) throws -> T {
        if (200..<300).contains(h.statusCode),
            let ok = try? JSONDecoder().decode(Envelope<T>.self, from: data)
        {
            return ok.data
        }
        if let failed = try? JSONDecoder().decode(Failure.self, from: data) {
            throw NariError(
                status: h.statusCode,
                code: failed.error.code,
                message: failed.error.message,
                field: failed.error.field
            )
        }
        throw NariError(
            status: h.statusCode,
            code: "HTTP_\(h.statusCode)",
            message: "Request failed (\(h.statusCode))."
        )
    }

    private func perform<O: Decodable>(_ action: String, _ body: Data, key: String?) async throws -> O {
        let (data, h) = try await request("POST", "/api/actions/" + action, body: body, key: key)
        do {
            return try decode(data, h)
        } catch let e as NariError {
            if e.needsSignIn { remember(nil) }
            throw e
        }
    }

    public func query<O: Decodable>(_ action: String, _ body: Data) async throws -> O {
        try await perform(action, body, key: nil)
    }

    public func page<T: Decodable & Sendable>(_ action: String, _ body: Data) async throws -> Page<T> {
        guard let maxAge = config.cache[action] else { return try await query(action, body) }
        let slot = "cache-" + action
        do {
            let (data, h) = try await request("POST", "/api/actions/" + action, body: body, key: nil)
            let fresh: Page<T>
            do {
                fresh = try decode(data, h)
            } catch let e as NariError {
                if e.needsSignIn { remember(nil) }
                throw e
            }
            if let user = session?.user.id {
                let saved = CachedPage(user: user, input: body, response: data, at: Date())
                store.write(slot, try? JSONEncoder().encode(saved))
            }
            return fresh
        } catch let e as NariError {
            guard e.isOffline,
                let user = session?.user.id,
                let saved = store.read(slot).flatMap({ try? JSONDecoder().decode(CachedPage.self, from: $0) }),
                saved.user == user,
                saved.input == body,
                Date().timeIntervalSince(saved.at) <= Double(maxAge),
                var kept = (try? JSONDecoder().decode(Envelope<Page<T>>.self, from: saved.response))?.data
            else { throw e }
            kept.stale = true
            return kept
        }
    }

    private func attempt<O: Decodable>(_ action: String, _ body: Data) async throws -> (O?, String, NariError?) {
        let slot = action + "\u{0}" + body.base64EncodedString()
        let key = retryKeys[slot] ?? UUID().uuidString.lowercased()
        retryKeys[slot] = key
        do {
            let out: O = try await perform(action, body, key: key)
            retryKeys[slot] = nil
            return (out, key, nil)
        } catch let e as NariError {
            if !(e.isOffline || e.status == 503) { retryKeys[slot] = nil }
            return (nil, key, e)
        }
    }

    public func send<O: Decodable>(_ action: String, _ body: Data) async throws -> O {
        let (out, _, failed): (O?, String, NariError?) = try await attempt(action, body)
        if let out { return out }
        throw failed ?? NariError(status: 0, code: "NETWORK", message: "No connection to the server.")
    }

    public func sendOrQueue<O: Decodable & Sendable>(_ action: String, _ body: Data) async throws -> Sent<O> {
        let (out, key, failed): (O?, String, NariError?) = try await attempt(action, body)
        if let out { return .done(out) }
        let e = failed ?? NariError(status: 0, code: "NETWORK", message: "No connection to the server.")
        guard e.isOffline, let policy = config.offline[action] else { throw e }
        _ = expire()
        retryKeys[action + "\u{0}" + body.base64EncodedString()] = nil
        if queue.contains(where: { $0.action == action && $0.input == body }) { return .queued }
        guard queue.filter({ $0.action == action }).count < policy.maxQueued else {
            throw NariError(
                status: 0,
                code: "OFFLINE_QUEUE_FULL",
                message: "Too many changes are waiting for a connection. Reconnect and try again."
            )
        }
        queue.append(
            QueuedCall(action: action, input: body, key: key, queuedAt: Date(), user: session?.user.id ?? "")
        )
        saveQueue()
        return .queued
    }

    private func expire() -> [QueuedCall] {
        let now = Date()
        let owner = session?.user.id
        let old = queue.filter { call in
            guard let policy = config.offline[call.action] else { return true }
            if let owner, call.user != owner { return true }
            return now.timeIntervalSince(call.queuedAt) > Double(policy.maxAgeSeconds)
        }
        if !old.isEmpty {
            queue.removeAll { call in old.contains(where: { $0.key == call.key }) }
            saveQueue()
        }
        return old
    }

    public func flush() async -> FlushReport {
        var report = FlushReport()
        if flushing {
            report.remaining = queue.count
            return report
        }
        flushing = true
        defer { flushing = false }
        report.expired = expire()
        while let next = queue.first {
            do {
                let _: Anything = try await perform(next.action, next.input, key: next.key)
                report.sent += 1
            } catch let e as NariError {
                if e.holdsQueue {
                    report.stopped = e
                    break
                }
                report.dropped.append(DroppedCall(call: next, error: e))
            } catch {
                break
            }
            queue.removeAll { $0.key == next.key }
            saveQueue()
        }
        report.remaining = queue.count
        return report
    }

    private static func cookie(_ h: HTTPURLResponse) -> String? {
        guard let header = h.value(forHTTPHeaderField: "Set-Cookie"),
            let start = header.range(of: "nari_session=")
        else { return nil }
        let token = header[start.upperBound...].prefix { $0.isHexDigit }
        return token.isEmpty ? nil : String(token)
    }

    public func signIn(bootstrap: String) async throws -> NariUser {
        let token = bootstrap.components(separatedBy: "bootstrap=").last ?? bootstrap
        let body = try Self.encode(["token": token.trimmingCharacters(in: .whitespacesAndNewlines)])
        let (data, h) = try await request("POST", "/_nari/bootstrap", body: body)
        let _: Anything = try decode(data, h)
        guard let cookie = Self.cookie(h) else {
            throw NariError(status: h.statusCode, code: "UNAUTHENTICATED", message: "The server did not open a session.")
        }
        session = Stored(cookie: cookie, csrf: "", user: NariUser(id: "", label: ""))
        let (sessionData, sessionHead) = try await request("GET", "/_nari/session", body: nil)
        let me: SessionBody = try decode(sessionData, sessionHead)
        guard let u = me.user else {
            remember(nil)
            throw NariError(status: 401, code: "UNAUTHENTICATED", message: "The server did not open a session.")
        }
        let user = NariUser(id: u.id, label: u.label)
        remember(Stored(cookie: cookie, csrf: u.csrf, user: user))
        return user
    }

    #if canImport(CryptoKit)
    public nonisolated func beginSignIn() -> (url: URL, verifier: String) {
        let verifier = (0..<32).map { _ in String(format: "%02x", UInt8.random(in: 0...255)) }.joined()
        let challenge = SHA256.hash(data: Data(verifier.utf8)).map { String(format: "%02x", $0) }.joined()
        var base = config.baseURL.absoluteString
        while base.hasSuffix("/") { base.removeLast() }
        return (URL(string: base + "/_nari/login?client_challenge=" + challenge) ?? config.baseURL, verifier)
    }
    #endif

    public func finishSignIn(callback: URL, verifier: String) async throws -> NariUser {
        let code = URLComponents(url: callback, resolvingAgainstBaseURL: false)?
            .queryItems?.first { $0.name == "code" }?.value ?? ""
        let body = try Self.encode(["code": code, "verifier": verifier])
        remember(nil)
        let (data, h) = try await request("POST", "/_nari/mobile/session", body: body)
        let me: SessionBody = try decode(data, h)
        guard let u = me.user, let cookie = Self.cookie(h) else {
            throw NariError(status: 401, code: "UNAUTHENTICATED", message: "The server did not open a session.")
        }
        let user = NariUser(id: u.id, label: u.label)
        remember(Stored(cookie: cookie, csrf: u.csrf, user: user))
        return user
    }

    public func signOut() async {
        if session != nil {
            _ = try? await request("POST", "/_nari/logout", body: Data("{}".utf8))
        }
        for action in config.cache.keys {
            store.write("cache-" + action, nil)
        }
        remember(nil)
    }
}
