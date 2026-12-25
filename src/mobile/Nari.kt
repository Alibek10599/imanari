package __PACKAGE__

import java.io.File
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URL
import java.security.MessageDigest
import java.security.SecureRandom
import java.util.UUID
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject

class NariError(
    val status: Int,
    val code: String,
    override val message: String,
    val field: String? = null,
) : Exception(message) {
    val isOffline: Boolean get() = code == "NETWORK"
    val needsUpdate: Boolean get() = code == "CLIENT_TOO_OLD"
    val needsSignIn: Boolean get() = status == 401
    internal val holdsQueue: Boolean
        get() = isOffline || needsSignIn || needsUpdate || code == "CLIENT_TOO_NEW" || status == 429 || status >= 500
}

interface NariStore {
    fun read(key: String): String?
    fun write(key: String, value: String?)
}

class MemoryStore : NariStore {
    private val values = HashMap<String, String>()

    @Synchronized
    override fun read(key: String): String? = values[key]

    @Synchronized
    override fun write(key: String, value: String?) {
        if (value == null) values.remove(key) else values[key] = value
    }
}

class FileStore(private val directory: File) : NariStore {
    private fun file(key: String) = File(directory, "nari-$key.json")

    @Synchronized
    override fun read(key: String): String? = file(key).takeIf { it.isFile }?.readText()

    @Synchronized
    override fun write(key: String, value: String?) {
        directory.mkdirs()
        if (value == null) {
            file(key).delete()
            return
        }
        val pending = File(directory, "nari-$key.tmp")
        pending.writeText(value)
        if (!pending.renameTo(file(key))) {
            file(key).writeText(value)
            pending.delete()
        }
    }
}

data class OfflinePolicy(val maxQueued: Int, val maxAgeSeconds: Long)

data class NariConfig(
    val baseUrl: String,
    val app: String,
    val contractVersion: Int,
    val identity: String,
    val scheme: String,
    val offline: Map<String, OfflinePolicy>,
    val cache: Map<String, Long> = emptyMap(),
)

data class NariUser(val id: String, val label: String)

data class QueuedCall(val action: String, val input: String, val key: String, val queuedAtMs: Long, val user: String)

class DroppedCall(val call: QueuedCall, val error: NariError)

class FlushReport(
    val sent: Int,
    val dropped: List<DroppedCall>,
    val expired: List<QueuedCall>,
    val remaining: Int,
    val stopped: NariError?,
)

sealed class Sent<out T> {
    data class Done<T>(val value: T) : Sent<T>()

    object Queued : Sent<Nothing>()

    val isQueued: Boolean get() = this is Queued

    fun <R> map(transform: (T) -> R): Sent<R> = when (this) {
        is Done -> Done(transform(value))
        is Queued -> Queued
    }
}

data class Page<T>(val items: List<T>, val nextCursor: String?, val stale: Boolean = false)

fun <T> nariPage(data: JSONObject, stale: Boolean = false, item: (JSONObject) -> T): Page<T> {
    val array = data.getJSONArray("items")
    val items = (0 until array.length()).map { item(array.getJSONObject(it)) }
    return Page(items, if (data.isNull("next_cursor")) null else data.getString("next_cursor"), stale)
}

class NariClient(
    val config: NariConfig,
    private val store: NariStore,
    private val now: () -> Long = System::currentTimeMillis,
) {
    private class Reply(val status: Int, val body: String, val cookies: List<String>)

    private val lock = Mutex()
    private var cookie: String? = null
    private var csrf: String = ""
    private val queue = ArrayList<QueuedCall>()
    private val retryKeys = HashMap<String, String>()

    @Volatile
    private var waiting: List<QueuedCall> = emptyList()

    @Volatile
    var user: NariUser? = null
        private set

    init {
        store.read("session")?.let { text ->
            try {
                val o = JSONObject(text)
                cookie = o.getString("cookie")
                csrf = o.getString("csrf")
                user = NariUser(o.getString("id"), o.getString("label"))
            } catch (e: JSONException) {
                cookie = null
            }
        }
        store.read("queue")?.let { text ->
            try {
                val array = JSONArray(text)
                for (i in 0 until array.length()) {
                    val o = array.getJSONObject(i)
                    queue.add(
                        QueuedCall(
                            o.getString("action"),
                            o.getString("input"),
                            o.getString("key"),
                            o.getLong("queued_at_ms"),
                            o.getString("user"),
                        ),
                    )
                }
            } catch (e: JSONException) {
                queue.clear()
            }
        }
        waiting = queue.toList()
    }

    fun pending(): List<QueuedCall> = waiting

    private fun remember(newCookie: String?, newCsrf: String, newUser: NariUser?) {
        cookie = newCookie
        csrf = newCsrf
        user = newUser
        if (newCookie == null || newUser == null) {
            store.write("session", null)
            return
        }
        val o = JSONObject().put("cookie", newCookie).put("csrf", newCsrf).put("id", newUser.id).put("label", newUser.label)
        store.write("session", o.toString())
    }

    private fun saveQueue() {
        waiting = queue.toList()
        val array = JSONArray()
        for (call in queue) {
            array.put(
                JSONObject().put("action", call.action).put("input", call.input).put("key", call.key)
                    .put("queued_at_ms", call.queuedAtMs).put("user", call.user),
            )
        }
        store.write("queue", array.toString())
    }

    private suspend fun request(method: String, path: String, body: String?, key: String? = null): Reply =
        withContext(Dispatchers.IO) {
            try {
                val c = URL(config.baseUrl.trimEnd('/') + path).openConnection() as HttpURLConnection
                try {
                    c.requestMethod = method
                    c.connectTimeout = 15000
                    c.readTimeout = 15000
                    c.instanceFollowRedirects = false
                    c.useCaches = false
                    c.setRequestProperty("X-Nari-Contract", config.contractVersion.toString())
                    cookie?.let {
                        c.setRequestProperty("Cookie", "nari_session=$it")
                        c.setRequestProperty("X-Nari-CSRF", csrf)
                    }
                    key?.let { c.setRequestProperty("Idempotency-Key", it) }
                    if (body != null) {
                        c.doOutput = true
                        c.setRequestProperty("Content-Type", "application/json")
                        c.outputStream.use { it.write(body.toByteArray()) }
                    }
                    val status = c.responseCode
                    val stream = if (status in 200..299) c.inputStream else c.errorStream
                    val text = stream?.bufferedReader()?.use { it.readText() } ?: ""
                    val cookies = c.headerFields.filterKeys { it.equals("Set-Cookie", ignoreCase = true) }.values.flatten()
                    Reply(status, text, cookies)
                } finally {
                    c.disconnect()
                }
            } catch (e: IOException) {
                throw NariError(0, "NETWORK", "No connection to the server.")
            }
        }

    private fun data(r: Reply): JSONObject {
        val o = try {
            JSONObject(r.body)
        } catch (e: JSONException) {
            null
        }
        val data = o?.optJSONObject("data")
        if (r.status in 200..299 && data != null) return data
        val error = o?.optJSONObject("error")
        if (error != null) {
            val field = if (error.isNull("field")) null else error.optString("field")
            throw NariError(r.status, error.optString("code"), error.optString("message"), field)
        }
        throw NariError(r.status, "HTTP_${r.status}", "Request failed (${r.status}).")
    }

    private fun sessionCookie(r: Reply): String? =
        r.cookies.firstOrNull { it.startsWith("nari_session=") }
            ?.removePrefix("nari_session=")
            ?.takeWhile { it.isLetterOrDigit() }
            ?.takeIf { it.isNotEmpty() }

    private suspend fun perform(action: String, body: String, key: String?): JSONObject {
        try {
            return data(request("POST", "/api/actions/$action", body, key))
        } catch (e: NariError) {
            if (e.needsSignIn) remember(null, "", null)
            throw e
        }
    }

    suspend fun query(action: String, input: JSONObject): JSONObject = lock.withLock {
        perform(action, input.toString(), null)
    }

    suspend fun queryCached(action: String, input: JSONObject): Pair<JSONObject, Boolean> = lock.withLock {
        val body = input.toString()
        val maxAge = config.cache[action] ?: return@withLock Pair(perform(action, body, null), false)
        val slot = "cache-$action"
        try {
            val data = perform(action, body, null)
            val owner = user
            if (owner != null) {
                store.write(
                    slot,
                    JSONObject().put("user", owner.id).put("input", body).put("data", data).put("at_ms", now()).toString(),
                )
            }
            Pair(data, false)
        } catch (e: NariError) {
            val saved = try {
                store.read(slot)?.let { JSONObject(it) }
            } catch (broken: JSONException) {
                null
            }
            val fits = e.isOffline && saved != null && saved.optString("user") == user?.id &&
                saved.optString("input") == body && now() - saved.optLong("at_ms") <= maxAge * 1000
            val data = saved?.optJSONObject("data")
            if (!fits || data == null) throw e
            Pair(data, true)
        }
    }

    private suspend fun attempt(action: String, body: String): Pair<String, Result<JSONObject>> {
        val slot = action + "\u0000" + body
        val key = retryKeys.getOrPut(slot) { UUID.randomUUID().toString() }
        return try {
            val out = perform(action, body, key)
            retryKeys.remove(slot)
            key to Result.success(out)
        } catch (e: NariError) {
            if (!(e.isOffline || e.status == 503)) retryKeys.remove(slot)
            key to Result.failure(e)
        }
    }

    suspend fun send(action: String, input: JSONObject): JSONObject = lock.withLock {
        attempt(action, input.toString()).second.getOrThrow()
    }

    suspend fun sendOrQueue(action: String, input: JSONObject): Sent<JSONObject> = lock.withLock {
        val body = input.toString()
        val (key, result) = attempt(action, body)
        result.getOrNull()?.let { return@withLock Sent.Done(it) }
        val e = result.exceptionOrNull() as? NariError ?: throw result.exceptionOrNull()!!
        val policy = config.offline[action]
        if (!e.isOffline || policy == null) throw e
        expire()
        retryKeys.remove(action + "\u0000" + body)
        if (queue.any { it.action == action && it.input == body }) return@withLock Sent.Queued
        if (queue.count { it.action == action } >= policy.maxQueued) {
            throw NariError(0, "OFFLINE_QUEUE_FULL", "Too many changes are waiting for a connection. Reconnect and try again.")
        }
        queue.add(QueuedCall(action, body, key, now(), user?.id ?: ""))
        saveQueue()
        Sent.Queued
    }

    private fun expire(): List<QueuedCall> {
        val owner = user?.id
        val old = queue.filter { call ->
            val policy = config.offline[call.action]
            policy == null || (owner != null && call.user != owner) || now() - call.queuedAtMs > policy.maxAgeSeconds * 1000
        }
        if (old.isNotEmpty()) {
            queue.removeAll(old.toSet())
            saveQueue()
        }
        return old
    }

    suspend fun flush(): FlushReport = lock.withLock {
        val expired = expire()
        val dropped = ArrayList<DroppedCall>()
        var sent = 0
        var stopped: NariError? = null
        while (queue.isNotEmpty()) {
            val next = queue.first()
            try {
                perform(next.action, next.input, next.key)
                sent += 1
            } catch (e: NariError) {
                if (e.holdsQueue) {
                    stopped = e
                    break
                }
                dropped.add(DroppedCall(next, e))
            }
            queue.remove(next)
            saveQueue()
        }
        FlushReport(sent, dropped, expired, queue.size, stopped)
    }

    suspend fun signIn(bootstrap: String): NariUser = lock.withLock {
        val token = bootstrap.substringAfterLast("bootstrap=").trim()
        val opened = request("POST", "/_nari/bootstrap", JSONObject().put("token", token).toString())
        data(opened)
        val newCookie = sessionCookie(opened)
            ?: throw NariError(opened.status, "UNAUTHENTICATED", "The server did not open a session.")
        cookie = newCookie
        val me = data(request("GET", "/_nari/session", null)).optJSONObject("user")
        if (me == null) {
            remember(null, "", null)
            throw NariError(401, "UNAUTHENTICATED", "The server did not open a session.")
        }
        val signedIn = NariUser(me.getString("id"), me.getString("label"))
        remember(newCookie, me.getString("csrf"), signedIn)
        signedIn
    }

    fun beginSignIn(): String {
        val bytes = ByteArray(32)
        SecureRandom().nextBytes(bytes)
        val verifier = bytes.joinToString("") { "%02x".format(it) }
        val challenge = MessageDigest.getInstance("SHA-256").digest(verifier.toByteArray()).joinToString("") { "%02x".format(it) }
        store.write("signin", verifier)
        return config.baseUrl.trimEnd('/') + "/_nari/login?client_challenge=" + challenge
    }

    suspend fun finishSignIn(callback: String): NariUser = lock.withLock {
        val code = callback.substringAfter("code=", "").substringBefore("&")
        val verifier = store.read("signin") ?: ""
        store.write("signin", null)
        remember(null, "", null)
        val body = JSONObject().put("code", code).put("verifier", verifier).toString()
        val opened = request("POST", "/_nari/mobile/session", body)
        val me = data(opened).optJSONObject("user")
        val newCookie = sessionCookie(opened)
        if (me == null || newCookie == null) {
            throw NariError(401, "UNAUTHENTICATED", "The server did not open a session.")
        }
        val signedIn = NariUser(me.getString("id"), me.getString("label"))
        remember(newCookie, me.getString("csrf"), signedIn)
        signedIn
    }

    suspend fun signOut() = lock.withLock {
        if (cookie != null) {
            try {
                request("POST", "/_nari/logout", "{}")
            } catch (e: NariError) {
                remember(null, "", null)
            }
        }
        for (action in config.cache.keys) store.write("cache-$action", null)
        remember(null, "", null)
    }
}
