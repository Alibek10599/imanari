package __PACKAGE__

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.launch

class NariApp(val client: NariClient) {
    var user by mutableStateOf(client.user)
        private set
    var updateRequired by mutableStateOf(false)
        private set
    var waiting by mutableStateOf(client.pending().size)
        private set
    var notice by mutableStateOf<String?>(null)

    fun restore() {
        user = client.user
        waiting = client.pending().size
    }

    fun explain(e: NariError): String {
        if (e.needsUpdate) updateRequired = true
        if (e.needsSignIn) user = client.user
        return e.message
    }

    suspend fun sync() {
        val report = client.flush()
        waiting = report.remaining
        val lost = report.dropped.size + report.expired.size
        if (lost > 0) {
            notice = "$lost change(s) made offline could not be applied and were dropped."
        }
        report.stopped?.let { explain(it) }
    }

    suspend fun signIn(bootstrap: String): String? = try {
        user = client.signIn(bootstrap)
        null
    } catch (e: NariError) {
        explain(e)
    }

    suspend fun finishSignIn(callback: String): String? = try {
        user = client.finishSignIn(callback)
        null
    } catch (e: NariError) {
        explain(e)
    }

    suspend fun signOut() {
        client.signOut()
        user = null
    }
}

class NariList<T>(private val app: NariApp, private val load: suspend (String?) -> Page<T>) {
    var items by mutableStateOf<List<T>>(emptyList())
        private set
    var next by mutableStateOf<String?>(null)
        private set
    var loading by mutableStateOf(false)
        private set
    var stale by mutableStateOf(false)
        private set
    var problem by mutableStateOf<String?>(null)
    var status by mutableStateOf<String?>(null)

    suspend fun refresh() = fetch(null)

    suspend fun more() {
        next?.let { fetch(it) }
    }

    private suspend fun fetch(after: String?) {
        loading = true
        try {
            val page = load(after)
            items = if (after == null) page.items else items + page.items
            next = page.nextCursor
            stale = page.stale
            problem = null
        } catch (e: NariError) {
            problem = app.explain(e)
        } finally {
            loading = false
        }
    }

    suspend fun run(done: String, work: suspend () -> Boolean): Boolean {
        problem = null
        status = null
        return try {
            if (work()) {
                status = "Saved on this device. It will be sent when you are back online."
                app.restore()
            } else {
                status = done
                refresh()
            }
            true
        } catch (e: NariError) {
            if (e.code == "REVISION_CONFLICT") {
                refresh()
                problem = "This item changed since it was loaded. The list has been refreshed; review it and try again."
            } else {
                problem = app.explain(e)
            }
            false
        }
    }
}

@Composable
fun NariNotices(app: NariApp, list: NariList<*>) {
    val scope = rememberCoroutineScope()
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        list.problem?.let { Text(it, color = MaterialTheme.colorScheme.error) }
        list.status?.let { Text(it) }
        if (list.stale) {
            Text(
                "No connection. This is the list as it was last loaded on this device.",
                color = MaterialTheme.colorScheme.tertiary,
            )
        }
        app.notice?.let { Text(it, color = MaterialTheme.colorScheme.tertiary) }
        if (app.waiting > 0) {
            Row {
                Text("${app.waiting} change(s) waiting for a connection", Modifier.weight(1f))
                TextButton(onClick = {
                    scope.launch {
                        app.sync()
                        list.refresh()
                    }
                }) { Text("Send now") }
            }
        }
    }
}

@Composable
fun NariSignIn(app: NariApp) {
    val scope = rememberCoroutineScope()
    val browser = LocalUriHandler.current
    var bootstrap by remember { mutableStateOf("") }
    var problem by remember { mutableStateOf<String?>(null) }
    Column(Modifier.padding(24.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
        Text("Sign in to continue", style = MaterialTheme.typography.titleMedium)
        if (app.client.config.identity == "oidc") {
            Button(onClick = { browser.openUri(app.client.beginSignIn()) }) { Text("Sign in") }
        } else {
            Text("Paste the bootstrap URL that `nari dev` printed.", style = MaterialTheme.typography.bodySmall)
            OutlinedTextField(
                value = bootstrap,
                onValueChange = { bootstrap = it },
                label = { Text("Bootstrap URL or token") },
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
            )
            Button(enabled = bootstrap.isNotEmpty(), onClick = {
                scope.launch { problem = app.signIn(bootstrap) }
            }) { Text("Sign in") }
        }
        problem?.let { Text(it, color = MaterialTheme.colorScheme.error) }
    }
}

@Composable
fun NariRoot(app: NariApp, content: @Composable () -> Unit) {
    LaunchedEffect(Unit) {
        app.restore()
        app.sync()
    }
    when {
        app.updateRequired -> Column(Modifier.padding(24.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text("Update required", style = MaterialTheme.typography.titleMedium)
            Text("This version of the app is no longer supported. Update it to continue.")
        }
        app.user == null -> NariSignIn(app)
        else -> content()
    }
}
