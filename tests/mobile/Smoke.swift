import ErrandsClient
import Foundation

func fail(_ message: String) -> Never {
    print("SMOKE FAILED: " + message)
    exit(1)
}

func check(_ ok: Bool, _ message: String) {
    if !ok { fail(message) }
}

let env = ProcessInfo.processInfo.environment
guard let live = env["NARI_URL"].flatMap(URL.init(string:)),
    let dead = env["NARI_DEAD_URL"].flatMap(URL.init(string:)),
    let bootstrap = env["NARI_BOOTSTRAP"],
    let scratch = env["NARI_SCRATCH"]
else { fail("NARI_URL, NARI_DEAD_URL, NARI_BOOTSTRAP and NARI_SCRATCH are required") }

let store = FileStore(directory: URL(fileURLWithPath: scratch))
let online = ErrandsApi(baseURL: live, store: store)

do {
    _ = try await online.listErrands()
    fail("a signed-out client listed errands")
} catch let e as NariError {
    check(e.needsSignIn, "expected a sign-in error, got \(e.code)")
}

let user = try await online.client.signIn(bootstrap: "http://127.0.0.1/#bootstrap=" + bootstrap)
check(!user.id.isEmpty, "sign-in returned no user")

guard case .done(let first) = try await online.addErrand(priority: 2, title: "Pick up the parcel", urgent: true)
else { fail("an online insert was queued") }
check(first.title == "Pick up the parcel" && first.urgent && !first.done && first.revision == 1, "unexpected record \(first)")

do {
    _ = try await online.addErrand(priority: 9, title: "Too eager", urgent: false)
    fail("a rule violation was accepted")
} catch let e as NariError {
    check(e.code == "RULE_FAILED" && e.status == 422, "expected RULE_FAILED, got \(e.code)")
}
check(await online.client.pending.isEmpty, "a rejected call was queued")

let offline = ErrandsApi(baseURL: dead, store: store)
check(await offline.client.user == user, "the session was not restored from the store")
check(try await offline.finish(id: first.id, revision: 1).isQueued, "an offline update was not queued")
check(try await offline.finish(id: first.id, revision: 1).isQueued, "a repeated offline update was not accepted")
check(try await offline.addErrand(priority: 1, title: "Made offline", urgent: false).isQueued, "an offline insert was not queued")
check(await offline.client.pending.count == 2, "expected two queued calls")
do {
    _ = try await offline.listErrands()
    fail("a read succeeded without a server")
} catch let e as NariError {
    check(e.isOffline, "expected a network error, got \(e.code)")
}
let held = await offline.client.flush()
check(held.sent == 0 && held.remaining == 2 && held.stopped?.isOffline == true, "an offline flush must keep the queue")

let back = ErrandsApi(baseURL: live, store: store)
check(await back.client.pending.count == 2, "the queue was not restored from the store")
let sent = await back.client.flush()
check(sent.sent == 2 && sent.remaining == 0 && sent.dropped.isEmpty, "replay failed: \(sent)")
let after = try await back.listErrands()
check(after.items.count == 2, "expected two errands, got \(after.items.count)")
check(after.items.first { $0.id == first.id }?.done == true, "the queued update was not applied")
check(after.items.contains { $0.title == "Made offline" }, "the queued insert was not applied")

let stale = ErrandsApi(baseURL: dead, store: store)
let kept = try await stale.listErrands()
check(kept.stale && kept.items.count == 2 && !after.stale, "the last loaded list was not served offline")
do {
    _ = try await stale.listErrands(limit: 1)
    fail("a list that was never loaded was served from the cache")
} catch let e as NariError {
    check(e.isOffline, "expected a network error, got \(e.code)")
}
check(try await stale.finish(id: first.id, revision: 1).isQueued, "a stale update was not queued")
let reloaded = ErrandsApi(baseURL: live, store: store)
let dropped = await reloaded.client.flush()
check(
    dropped.dropped.count == 1 && dropped.dropped[0].error.code == "REVISION_CONFLICT" && dropped.remaining == 0,
    "a conflicting queued change must be dropped: \(dropped)"
)

let newer = NariClient(
    config: NariConfig(
        baseURL: live,
        app: "errands",
        contractVersion: ErrandsApi.contractVersion + 1,
        identity: "local_dev",
        scheme: "nari-errands",
        offline: [:]
    ),
    store: store
)
do {
    let _: Page<ErrandRecord> = try await newer.query("list_errands", NariClient.encode([:]))
    fail("a client newer than the backend was served")
} catch let e as NariError {
    check(e.code == "CLIENT_TOO_NEW", "expected CLIENT_TOO_NEW, got \(e.code)")
}

let foreign = "[{\"action\":\"finish\",\"input\":\"e30=\",\"key\":\"k1\",\"queuedAt\":\(Date().timeIntervalSinceReferenceDate),\"user\":\"someone-else\"}]"
store.write("queue", Data(foreign.utf8))
let shared = ErrandsApi(baseURL: live, store: store)
check(await shared.client.pending.count == 1, "the foreign queue entry was not loaded")
let refused = await shared.client.flush()
check(refused.sent == 0 && refused.expired.count == 1 && refused.remaining == 0, "another user's queued change must never be sent: \(refused)")

await reloaded.client.signOut()
check(await reloaded.client.user == nil, "sign-out kept the session")
check(store.read("cache-list_errands") == nil, "sign-out kept the cached list")
print("SMOKE OK")
