package dev.shynewt.shyspace.notices

import android.util.Log
import dev.shynewt.shyspace.core.ShyCore
import dev.shynewt.shyspace.core.coreCall
import java.util.Base64
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import uniffi.shy_ffi.ShyException
import uniffi.shy_ffi.ShyWorkspace

/** Where everything about notices logs. */
const val NOTICES_LOG_TAG = "shyspace.notices"

/** How notices reach this phone, for the line in You › Notifications. */
enum class PushStatus {
    /** Notifications are off for the app in Android's settings. */
    OFF,

    /** No workspace has added this phone yet, so it can't register. */
    BEING_ADDED,

    /** No distributor, or it refused: only background checks bring messages. */
    NO_WAY_TO_PUSH,

    WORKING,

    /** Nothing sends notices yet, so only background checks bring messages, however the phone is registered. */
    CHECKS_ONLY,
}

/**
 * Whether members' devices send notices yet. Until they do, the phone still registers, so it can
 * receive them the day they start, but its line and its checks count on background checks alone.
 */
const val ARE_NOTICES_SENT = false

/** Runs the background check every so often, or not at all. */
interface BackgroundChecks {
    fun every(minutes: Long)

    fun stop()
}

/**
 * Keeps every workspace registered for notices through the distributor [pickDistributor] picks,
 * with no question asked: at each start, after a link, once the phone is added, after a removal,
 * and in each background check. The core keeps the keys; this registers them with the push service
 * and hands back what it reports. A workspace that left the phone is unregistered, and nothing kept
 * or shown for it stays.
 */
class PushSetup(
    private val core: ShyCore,
    private val settings: NoticeSettings,
    private val distributors: PushDistributors,
    private val checks: BackgroundChecks,
    private val handling: NoticeHandling,
    /** What the distributor shows for every registration: the app's name, never a workspace's. */
    private val label: String,
    /** Whether Android lets the app notify, as the phone's settings say now. */
    private val areNotificationsEnabled: () -> Boolean,
    private val areNoticesSent: Boolean,
) {
    private val mutableStatus = MutableStateFlow<PushStatus?>(null)

    /** Null until the first refresh, and while there is no workspace. */
    val status: StateFlow<PushStatus?> = mutableStatus.asStateFlow()

    private val turn = Mutex()

    /** The workspaces registered by the last refresh. */
    private var registered = emptySet<String>()

    suspend fun refresh() = turn.withLock {
        core.app.openAll()
        forgetWorkspacesGone()
        // Each handle is closed after: one left open keeps its workspace from being removed.
        val workspaces = core.app.workspaces().mapNotNull { core.app.workspace(it.workspaceId) }
        try {
            mutableStatus.value = when {
                workspaces.isEmpty() -> null.also { checks.stop() }
                !areNotificationsEnabled() -> {
                    workspaces.forEach { withdraw(it) }
                    checks.stop()
                    PushStatus.OFF
                }
                else -> reported(register(workspaces))
            }
        } finally {
            workspaces.forEach { it.close() }
        }
    }

    private suspend fun register(workspaces: List<ShyWorkspace>): PushStatus {
        val added = workspaces.filterNot { it.isReadingOnly() }
        if (added.isEmpty()) return PushStatus.BEING_ADDED
        val saved = distributors.saved()
        val picked = pickDistributor(distributors.available(), distributors.ownPackage, saved, distributors.phoneDefault())
        if (picked == null) {
            added.forEach { withdraw(it) }
            return PushStatus.NO_WAY_TO_PUSH
        }
        val isNewWay = picked != saved
        if (isNewWay) distributors.save(picked)
        for (workspace in added) {
            if (isNewWay) settings.setFailed(workspace.workspaceId(), false)
            val existing = if (isNewWay) null else workspace.noticeVapidKey()
            val vapidKey = existing ?: workspace.beginNoticeRegistration()
            workspace.rotateNoticeKeyIfDue()
            distributors.register(settings.instanceOf(workspace.workspaceId()), label, vapidKey)
        }
        registered = added.map { it.workspaceId() }.toSet()
        return statusOfRegistered()
    }

    private suspend fun statusOfRegistered(): PushStatus {
        val failed = settings.failedWorkspaces.first()
        return if (registered.any { it in failed }) PushStatus.NO_WAY_TO_PUSH else PushStatus.WORKING
    }

    /** What the line says for [status], with background checks as often as that calls for. */
    private fun reported(status: PushStatus): PushStatus {
        val line = if (areNoticesSent) status else PushStatus.CHECKS_ONLY
        checks.every(if (line == PushStatus.WORKING) USUAL_MINUTES else SOON_MINUTES)
        return line
    }

    /** Keeps the registrations current, then checks every workspace that opened; neither failing stops the other. */
    suspend fun checkInBackground(deadlineMs: Long, onFailure: (String) -> Unit) {
        coreCall(onFailure) { refresh() }
        handling.checkAll(deadlineMs, onFailure)
    }

    private suspend fun withdraw(workspace: ShyWorkspace) {
        settings.madeInstanceOf(workspace.workspaceId())?.let { distributors.unregister(it) }
        stopNotices(workspace)
    }

    /**
     * The core forgets [workspace]'s keys, a push still on its way under its old name is let go,
     * and no notice kept for it waits on keys that are gone.
     */
    private suspend fun stopNotices(workspace: ShyWorkspace) {
        val workspaceId = workspace.workspaceId()
        workspace.withdrawNotices()
        settings.forgetInstance(workspaceId)
        handling.forgetNotices(workspaceId)
    }

    private suspend fun forgetWorkspacesGone() {
        val onPhone = core.app.workspaces().map { it.workspaceId }.toSet()
        for (workspaceId in settings.workspaces() + handling.workspacesKept() - onPhone) {
            settings.madeInstanceOf(workspaceId)?.let { distributors.unregister(it) }
            settings.forget(workspaceId)
            handling.forgetWorkspace(workspaceId)
        }
    }

    /**
     * Keeps where the push service delivers for [instance]. One the core refuses (not https on
     * port 443 at a name, or keys of the wrong shape) counts as a failed registration.
     */
    suspend fun onNewEndpoint(instance: String, url: String, publicKey: String?, authSecret: String?) {
        val workspace = workspaceOf(instance) ?: return
        workspace.use {
            if (publicKey == null || authSecret == null) return onFailed(instance)
            val decoder = Base64.getUrlDecoder()
            try {
                workspace.finishNoticeRegistration(url, decoder.decode(publicKey), decoder.decode(authSecret))
            } catch (refused: ShyException) {
                return onFailed(instance)
            } catch (refused: IllegalArgumentException) {
                return onFailed(instance)
            }
            settings.setFailed(workspace.workspaceId(), false)
        }
        refreshStatus()
    }

    /** The push service refused [instance], or stopped delivering for it. */
    suspend fun onFailed(instance: String) {
        workspaceOf(instance)?.use { workspace ->
            stopNotices(workspace)
            settings.setFailed(workspace.workspaceId(), true)
        } ?: return
        refreshStatus()
    }

    /** Only the answer changes the line; registering again would only bring the same answer back. */
    private suspend fun refreshStatus() = turn.withLock {
        val status = mutableStatus.value
        if (status == PushStatus.WORKING || status == PushStatus.NO_WAY_TO_PUSH) mutableStatus.value = reported(statusOfRegistered())
    }

    /** A handle the caller closes. */
    private suspend fun workspaceOf(instance: String): ShyWorkspace? {
        val workspaceId = settings.workspaceOf(instance) ?: return null
        return core.openWorkspace(workspaceId) { reason -> Log.w(NOTICES_LOG_TAG, "notices for a workspace that didn't open: $reason") }
    }

    private companion object {
        const val USUAL_MINUTES = 60L
        const val SOON_MINUTES = 15L
    }
}
