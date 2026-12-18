package dev.shynewt.shyspace.features.settings

import android.util.Log
import androidx.datastore.core.handlers.ReplaceFileCorruptionHandler
import androidx.datastore.preferences.core.PreferenceDataStoreFactory
import androidx.datastore.preferences.core.Preferences
import androidx.datastore.preferences.core.booleanPreferencesKey
import androidx.datastore.preferences.core.edit
import androidx.datastore.preferences.core.preferencesOf
import androidx.datastore.preferences.core.stringSetPreferencesKey
import dev.shynewt.shyspace.core.Removal
import java.io.File
import java.io.IOException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.catch
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking

/**
 * Settings kept on this phone only, never synced, in [file]. Read once when made, so the first
 * frame already follows them. A file that's damaged or can't be read hides the screen content and
 * notification text, the safe side, rather than stopping the app from starting.
 */
class AppSettings(file: File, private val scope: CoroutineScope) {
    private val store = PreferenceDataStoreFactory.create(
        corruptionHandler = ReplaceFileCorruptionHandler { preferencesOf(HIDES_SCREEN_CONTENT to true, HIDES_NOTIFICATION_TEXT to true) },
        scope = scope,
        produceFile = { file },
    )

    /** Whether screenshots, screen recording and the recent-apps preview show nothing of the app. */
    val hidesScreenContent: StateFlow<Boolean> = hiding(HIDES_SCREEN_CONTENT)

    /** Whether notifications leave out what a message says: only who wrote it and where. */
    val hidesNotificationText: StateFlow<Boolean> = hiding(HIDES_NOTIFICATION_TEXT)

    private val mutableSaveFailed = MutableStateFlow(false)

    /** Whether the last change couldn't be written; the setting then stays as it was. */
    val saveFailed: StateFlow<Boolean> = mutableSaveFailed.asStateFlow()

    /**
     * By workspace id, the removal you chose Keep reading under, so Home asks once per removal
     * rather than at each start. A file that can't be read keeps none, so Home asks again.
     */
    val keptReading: StateFlow<Map<String, Removal>> = run {
        val kept = store.data
            .map { keptReadingIn(it) }
            .catch { error -> if (error is IOException) emit(emptyMap()) else throw error }
        kept.stateIn(scope, SharingStarted.Eagerly, runBlocking { kept.first() })
    }

    fun setHidesScreenContent(hides: Boolean) = save(HIDES_SCREEN_CONTENT, hides)

    fun setHidesNotificationText(hides: Boolean) = save(HIDES_NOTIFICATION_TEXT, hides)

    /**
     * Keeps [removal] as the one you read on under in [workspaceId], or forgets it when null. One
     * that can't be written is only logged: Home then asks again at the next start.
     */
    fun setKeptReading(workspaceId: String, removal: Removal?) {
        scope.launch {
            try {
                store.edit { preferences ->
                    val others = preferences[KEPT_READING].orEmpty().filterNot { workspaceOf(it) == workspaceId }.toSet()
                    preferences[KEPT_READING] = if (removal == null) others else others + "${removal.name}:$workspaceId"
                }
            } catch (error: IOException) {
                Log.w(LOG_TAG, "keeping a removal you read on under failed: ${error.message}")
            }
        }
    }

    private fun hiding(key: Preferences.Key<Boolean>): StateFlow<Boolean> {
        val hides = store.data
            .map { it[key] ?: false }
            .catch { error -> if (error is IOException) emit(true) else throw error }
        return hides.stateIn(scope, SharingStarted.Eagerly, runBlocking { hides.first() })
    }

    private fun save(key: Preferences.Key<Boolean>, value: Boolean) {
        scope.launch {
            mutableSaveFailed.value = try {
                store.edit { it[key] = value }
                false
            } catch (error: IOException) {
                true
            }
        }
    }

    private companion object {
        const val LOG_TAG = "shyspace"
        val HIDES_SCREEN_CONTENT = booleanPreferencesKey("hides_screen_content")
        val HIDES_NOTIFICATION_TEXT = booleanPreferencesKey("hides_notification_text")

        /** Each entry is a [Removal]'s name, a colon, then the workspace id. */
        val KEPT_READING = stringSetPreferencesKey("kept_reading_after_removal")

        fun workspaceOf(entry: String): String = entry.substringAfter(':')

        /** Entries of a kind this version doesn't know are left out, so Home asks. */
        fun keptReadingIn(preferences: Preferences): Map<String, Removal> =
            preferences[KEPT_READING].orEmpty().mapNotNull { entry ->
                val kind = Removal.entries.find { it.name == entry.substringBefore(':') } ?: return@mapNotNull null
                workspaceOf(entry) to kind
            }.toMap()
    }
}
