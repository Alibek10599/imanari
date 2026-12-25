package nari.errands

import java.io.File
import kotlinx.coroutines.runBlocking
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

class SmokeTest {
    private fun env(name: String) = System.getenv(name) ?: error("$name is required")

    private suspend fun refused(work: suspend () -> Unit): NariError {
        try {
            work()
        } catch (e: NariError) {
            return e
        }
        fail("the call was expected to fail")
        throw IllegalStateException()
    }

    @Test
    fun clientWorksOnlineAndOffline() = runBlocking {
        val live = env("NARI_URL")
        val dead = env("NARI_DEAD_URL")
        val store = FileStore(File(env("NARI_SCRATCH")))
        val online = ErrandsApi(live, store)

        assertTrue(refused { online.listErrands() }.needsSignIn)

        val user = online.client.signIn("http://127.0.0.1/#bootstrap=" + env("NARI_BOOTSTRAP"))
        assertTrue(user.id.isNotEmpty())

        val first = (online.addErrand(priority = 2, title = "Pick up the parcel", urgent = true) as Sent.Done).value
        assertEquals("Pick up the parcel", first.title)
        assertTrue(first.urgent && !first.done && first.revision == 1L)

        val rule = refused { online.addErrand(priority = 9, title = "Too eager", urgent = false) }
        assertEquals("RULE_FAILED", rule.code)
        assertEquals(422, rule.status)
        assertTrue(online.client.pending().isEmpty())

        val offline = ErrandsApi(dead, store)
        assertEquals(user, offline.client.user)
        assertTrue(offline.finish(id = first.id, revision = 1).isQueued)
        assertTrue(offline.finish(id = first.id, revision = 1).isQueued)
        assertTrue(offline.addErrand(priority = 1, title = "Made offline", urgent = false).isQueued)
        assertEquals(2, offline.client.pending().size)
        assertTrue(refused { offline.listErrands() }.isOffline)
        val held = offline.client.flush()
        assertTrue(held.sent == 0 && held.remaining == 2 && held.stopped?.isOffline == true)

        val back = ErrandsApi(live, store)
        assertEquals(2, back.client.pending().size)
        val sent = back.client.flush()
        assertTrue(sent.sent == 2 && sent.remaining == 0 && sent.dropped.isEmpty())
        val after = back.listErrands()
        assertEquals(2, after.items.size)
        assertTrue(after.items.first { it.id == first.id }.done)
        assertTrue(after.items.any { it.title == "Made offline" })

        val stale = ErrandsApi(dead, store)
        val kept = stale.listErrands()
        assertTrue(kept.stale && kept.items.size == 2 && !after.stale)
        assertTrue(refused { stale.listErrands(limit = 1) }.isOffline)
        assertTrue(stale.finish(id = first.id, revision = 1).isQueued)
        val reloaded = ErrandsApi(live, store)
        val dropped = reloaded.client.flush()
        assertEquals(1, dropped.dropped.size)
        assertEquals("REVISION_CONFLICT", dropped.dropped[0].error.code)
        assertEquals(0, dropped.remaining)

        val newer = NariClient(
            NariConfig(live, "errands", ErrandsApi.CONTRACT_VERSION + 1, "local_dev", "nari-errands", emptyMap()),
            store,
        )
        assertEquals("CLIENT_TOO_NEW", refused { newer.query("list_errands", JSONObject()) }.code)

        store.write(
            "queue",
            """[{"action":"finish","input":"{}","key":"k1","queued_at_ms":${System.currentTimeMillis()},"user":"someone-else"}]""",
        )
        val shared = ErrandsApi(live, store)
        assertEquals(1, shared.client.pending().size)
        val notMine = shared.client.flush()
        assertTrue(notMine.sent == 0 && notMine.expired.size == 1 && notMine.remaining == 0)

        reloaded.client.signOut()
        assertNull(reloaded.client.user)
        assertNull(store.read("cache-list_errands"))
    }
}
