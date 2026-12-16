package dev.shynewt.shyspace.notices

import androidx.datastore.core.handlers.ReplaceFileCorruptionHandler
import androidx.datastore.preferences.core.PreferenceDataStoreFactory
import androidx.datastore.preferences.core.booleanPreferencesKey
import androidx.datastore.preferences.core.edit
import androidx.datastore.preferences.core.emptyPreferences
import androidx.datastore.preferences.core.stringPreferencesKey
import java.io.File
import java.util.UUID
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.map

/**
 * What this phone keeps about notices, in [file], never synced: the name each workspace is
 * registered under with the push service, which registrations failed, and what was answered on
 * screen. A damaged file starts empty: the next start registers every workspace afresh.
 */
class NoticeSettings(file: File, scope: CoroutineScope) {
    private val store = PreferenceDataStoreFactory.create(
        corruptionHandler = ReplaceFileCorruptionHandler { emptyPreferences() },
        scope = scope,
        produceFile = { file },
    )

    /**
     * The name [workspaceId] is registered under with the push service, made once: random, so the
     * push service and the distributor never learn the workspace's id.
     */
    suspend fun instanceOf(workspaceId: String): String {
        val key = instanceKey(workspaceId)
        val saved = store.edit { preferences ->
            if (preferences[key] == null) preferences[key] = UUID.randomUUID().toString()
        }
        return checkNotNull(saved[key]) { "the instance was just saved" }
    }

    /** The workspace registered under [instance], if this phone made that name. */
    suspend fun workspaceOf(instance: String): String? = store.data.first().asMap().entries
        .firstOrNull { (key, value) -> key.name.startsWith(INSTANCE_PREFIX) && value == instance }
        ?.key?.name?.removePrefix(INSTANCE_PREFIX)

    /** The name [workspaceId] is registered under, if one was made and not forgotten since. */
    suspend fun madeInstanceOf(workspaceId: String): String? = store.data.first()[instanceKey(workspaceId)]

    /** A push for the name [workspaceId] was registered under is let go from now on; registering again makes a new one. */
    suspend fun forgetInstance(workspaceId: String) {
        store.edit { it.remove(instanceKey(workspaceId)) }
    }

    /** The workspaces this keeps anything about. */
    suspend fun workspaces(): Set<String> = store.data.first().asMap().keys.mapNotNull { key ->
        listOf(INSTANCE_PREFIX, FAILED_PREFIX).firstOrNull { key.name.startsWith(it) }?.let { key.name.removePrefix(it) }
    }.toSet()

    /** Forgets all this keeps about [workspaceId], which left the phone. */
    suspend fun forget(workspaceId: String) {
        store.edit { preferences ->
            preferences.remove(instanceKey(workspaceId))
            preferences.remove(failedKey(workspaceId))
        }
    }

    /** The workspaces whose registration the push service refused or ended. */
    val failedWorkspaces: Flow<Set<String>> = store.data.map { preferences ->
        preferences.asMap().filter { (key, value) -> key.name.startsWith(FAILED_PREFIX) && value == true }
            .keys.map { it.name.removePrefix(FAILED_PREFIX) }.toSet()
    }

    suspend fun setFailed(workspaceId: String, hasFailed: Boolean) {
        store.edit { it[failedKey(workspaceId)] = hasFailed }
    }

    /** Whether "Not now" put the Get ntfy card away from Home; Settings still shows it. */
    val isNtfyCardPutAway: Flow<Boolean> = store.data.map { it[NTFY_CARD_PUT_AWAY] ?: false }

    suspend fun putNtfyCardAway() {
        store.edit { it[NTFY_CARD_PUT_AWAY] = true }
    }

    /** Whether Android's question to allow notifications was asked: it is asked once. */
    suspend fun hasAskedToNotify(): Boolean = store.data.first()[ASKED_TO_NOTIFY] ?: false

    suspend fun noteAskedToNotify() {
        store.edit { it[ASKED_TO_NOTIFY] = true }
    }

    private companion object {
        const val INSTANCE_PREFIX = "instance:"
        const val FAILED_PREFIX = "failed:"
        val NTFY_CARD_PUT_AWAY = booleanPreferencesKey("ntfy_card_put_away")
        val ASKED_TO_NOTIFY = booleanPreferencesKey("asked_to_notify")

        fun instanceKey(workspaceId: String) = stringPreferencesKey(INSTANCE_PREFIX + workspaceId)

        fun failedKey(workspaceId: String) = booleanPreferencesKey(FAILED_PREFIX + workspaceId)
    }
}
