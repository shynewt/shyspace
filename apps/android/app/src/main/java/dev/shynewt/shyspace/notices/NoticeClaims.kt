package dev.shynewt.shyspace.notices

import androidx.datastore.core.handlers.ReplaceFileCorruptionHandler
import androidx.datastore.preferences.core.PreferenceDataStoreFactory
import androidx.datastore.preferences.core.edit
import androidx.datastore.preferences.core.emptyPreferences
import androidx.datastore.preferences.core.stringSetPreferencesKey
import java.io.File
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.first

/**
 * The notifications, by tag, that show a notice no sync has checked yet, kept in [file] beside
 * them rather than in their extras: an update Android drops would leave a checked one saying it
 * never was. A damaged file starts empty, so those count as checked.
 */
class NoticeClaims(file: File, scope: CoroutineScope) {
    private val store = PreferenceDataStoreFactory.create(
        corruptionHandler = ReplaceFileCorruptionHandler { emptyPreferences() },
        scope = scope,
        produceFile = { file },
    )

    suspend fun add(tag: String) {
        store.edit { it[TAGS] = it[TAGS].orEmpty() + tag }
    }

    suspend fun remove(tags: Collection<String>) {
        if (tags.isEmpty()) return
        store.edit { it[TAGS] = it[TAGS].orEmpty() - tags.toSet() }
    }

    /** Forgets the claims of notifications no longer showing. */
    suspend fun keepOnly(showing: Collection<String>) {
        store.edit { it[TAGS] = it[TAGS].orEmpty().intersect(showing.toSet()) }
    }

    suspend fun tags(): Set<String> = store.data.first()[TAGS].orEmpty()

    private companion object {
        val TAGS = stringSetPreferencesKey("claims")
    }
}
