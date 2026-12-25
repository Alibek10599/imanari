#if canImport(SwiftUI)
import SwiftUI
#if canImport(AuthenticationServices)
import AuthenticationServices
#endif

@MainActor
public final class NariApp: ObservableObject {
    public let client: NariClient
    @Published public private(set) var user: NariUser?
    @Published public private(set) var updateRequired = false
    @Published public private(set) var waiting = 0
    @Published public var notice: String?

    public init(client: NariClient) {
        self.client = client
    }

    public func restore() async {
        user = await client.user
        waiting = await client.pending.count
    }

    public func explain(_ error: Error) async -> String {
        guard let e = error as? NariError else { return "Something went wrong." }
        if e.needsUpdate { updateRequired = true }
        if e.needsSignIn { user = await client.user }
        return e.message
    }

    public func sync() async {
        let report = await client.flush()
        waiting = report.remaining
        let lost = report.dropped.count + report.expired.count
        if lost > 0 {
            notice = "\(lost) change(s) made offline could not be applied and were dropped."
        }
        if let stopped = report.stopped {
            _ = await explain(stopped)
        }
    }

    public func signIn(bootstrap: String) async -> String? {
        do {
            user = try await client.signIn(bootstrap: bootstrap)
            return nil
        } catch {
            return await explain(error)
        }
    }

    public func finishSignIn(callback: URL, verifier: String) async -> String? {
        do {
            user = try await client.finishSignIn(callback: callback, verifier: verifier)
            return nil
        } catch {
            return await explain(error)
        }
    }

    public func signOut() async {
        await client.signOut()
        user = nil
    }
}

@MainActor
public final class NariList<Item: Identifiable & Decodable & Sendable>: ObservableObject {
    @Published public private(set) var items: [Item] = []
    @Published public private(set) var next: String?
    @Published public private(set) var loading = false
    @Published public private(set) var stale = false
    @Published public var problem: String?
    @Published public var status: String?
    private let app: NariApp
    private let load: (String?) async throws -> Page<Item>

    public init(app: NariApp, load: @escaping (String?) async throws -> Page<Item>) {
        self.app = app
        self.load = load
    }

    public func refresh() async {
        await fetch(nil)
    }

    public func more() async {
        if let next { await fetch(next) }
    }

    private func fetch(_ after: String?) async {
        loading = true
        defer { loading = false }
        do {
            let page = try await load(after)
            items = after == nil ? page.items : items + page.items
            next = page.next_cursor
            stale = page.stale
            problem = nil
        } catch {
            problem = await app.explain(error)
        }
    }

    public func run(_ done: String, _ work: () async throws -> Bool) async -> Bool {
        problem = nil
        status = nil
        do {
            if try await work() {
                status = "Saved on this device. It will be sent when you are back online."
                await app.restore()
            } else {
                status = done
                await refresh()
            }
            return true
        } catch {
            if (error as? NariError)?.code == "REVISION_CONFLICT" {
                await refresh()
                problem = "This item changed since it was loaded. The list has been refreshed; review it and try again."
            } else {
                problem = await app.explain(error)
            }
            return false
        }
    }
}

@MainActor
public struct NariNotices<Item: Identifiable & Decodable & Sendable>: View {
    @ObservedObject var app: NariApp
    @ObservedObject var list: NariList<Item>

    public init(app: NariApp, list: NariList<Item>) {
        self.app = app
        self.list = list
    }

    public var body: some View {
        if let problem = list.problem {
            Text(problem).foregroundColor(.red)
        }
        if let status = list.status {
            Text(status).foregroundColor(.secondary)
        }
        if list.stale {
            Text("No connection. This is the list as it was last loaded on this device.").foregroundColor(.orange)
        }
        if let notice = app.notice {
            Text(notice).foregroundColor(.orange)
        }
        if app.waiting > 0 {
            HStack {
                Text("\(app.waiting) change(s) waiting for a connection")
                Spacer()
                Button("Send now") {
                    Task {
                        await app.sync()
                        await list.refresh()
                    }
                }
                .buttonStyle(.borderless)
            }
        }
    }
}

@MainActor
public struct NariSignIn: View {
    @ObservedObject var app: NariApp
    @State private var bootstrap = ""
    @State private var problem: String?
    @State private var busy = false
    #if canImport(AuthenticationServices)
    @Environment(\.webAuthenticationSession) private var web
    #endif

    public init(app: NariApp) {
        self.app = app
    }

    public var body: some View {
        VStack(spacing: 16) {
            Text("Sign in to continue").font(.headline)
            if app.client.config.identity == "oidc" {
                Button("Sign in") {
                    Task { await browserSignIn() }
                }
                .disabled(busy)
            } else {
                Text("Paste the bootstrap URL that `nari dev` printed.")
                    .font(.footnote)
                    .foregroundColor(.secondary)
                TextField("Bootstrap URL or token", text: $bootstrap)
                    .textFieldStyle(.roundedBorder)
                    .autocorrectionDisabled()
                Button("Sign in") {
                    Task {
                        busy = true
                        problem = await app.signIn(bootstrap: bootstrap)
                        busy = false
                    }
                }
                .disabled(busy || bootstrap.isEmpty)
            }
            if let problem {
                Text(problem).foregroundColor(.red)
            }
        }
        .padding()
    }

    private func browserSignIn() async {
        #if canImport(AuthenticationServices)
        busy = true
        defer { busy = false }
        let (url, verifier) = app.client.beginSignIn()
        do {
            let callback = try await web.authenticate(using: url, callbackURLScheme: app.client.config.scheme)
            problem = await app.finishSignIn(callback: callback, verifier: verifier)
        } catch {
            problem = "Sign-in was cancelled."
        }
        #else
        problem = "Browser sign-in is not available on this platform."
        #endif
    }
}

@MainActor
public struct NariRoot<Content: View>: View {
    @ObservedObject var app: NariApp
    private let content: () -> Content

    public init(app: NariApp, @ViewBuilder content: @escaping () -> Content) {
        self.app = app
        self.content = content
    }

    public var body: some View {
        Group {
            if app.updateRequired {
                VStack(spacing: 12) {
                    Text("Update required").font(.headline)
                    Text("This version of the app is no longer supported. Update it to continue.")
                        .multilineTextAlignment(.center)
                }
                .padding()
            } else if app.user == nil {
                NariSignIn(app: app)
            } else {
                content()
            }
        }
        .task {
            await app.restore()
            await app.sync()
        }
    }
}
#endif
