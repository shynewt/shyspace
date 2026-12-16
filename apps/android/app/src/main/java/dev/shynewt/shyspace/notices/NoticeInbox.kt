package dev.shynewt.shyspace.notices

import java.io.File
import java.util.UUID

/** A notice kept in the inbox until it is handled. */
class QueuedNotice(val file: File, val wire: ByteArray)

/**
 * Notices on disk until they are handled, so none is lost when Android ends the process between
 * a push and the work it starts: those that arrived, and those waiting for a sync, by workspace.
 * Each is a file of its own, written whole before it shows up, and read oldest first. A folder
 * keeps at most its newest [MAX_KEPT], none older than a day: what is let go still shows as a
 * saved alert after the next sync.
 */
class NoticeInbox(private val folder: File, private val clock: () -> Long = System::currentTimeMillis) {
    private var lastStamp = 0L

    fun addArrived(workspaceId: String, wire: ByteArray) = add(arrivedFolder(workspaceId), wire)

    fun arrived(workspaceId: String): List<QueuedNotice> = read(arrivedFolder(workspaceId))

    fun addWaiting(workspaceId: String, wire: ByteArray) = add(waitingFolder(workspaceId), wire)

    fun waiting(workspaceId: String): List<QueuedNotice> = read(waitingFolder(workspaceId))

    fun remove(notices: List<QueuedNotice>) {
        notices.forEach { notice -> delete(notice.file) }
    }

    /** Lets go of every notice kept for [workspaceId]. */
    fun clear(workspaceId: String) {
        for (kept in listOf(arrivedFolder(workspaceId), waitingFolder(workspaceId))) {
            check(kept.deleteRecursively()) { "couldn't empty $kept" }
        }
    }

    /** The workspaces with a folder here. */
    fun workspaces(): Set<String> = listOf(ARRIVED, WAITING).flatMap { kind -> folder.resolve(kind).list().orEmpty().toList() }.toSet()

    private fun arrivedFolder(workspaceId: String) = folder.resolve(ARRIVED).resolve(safeName(workspaceId))

    private fun waitingFolder(workspaceId: String) = folder.resolve(WAITING).resolve(safeName(workspaceId))

    private fun add(into: File, wire: ByteArray) {
        check(into.isDirectory || into.mkdirs()) { "couldn't make $into" }
        val name = "%020d-%s".format(nextStamp(), UUID.randomUUID())
        val partial = into.resolve("$name.partial")
        partial.writeBytes(wire)
        check(partial.renameTo(into.resolve("$name.notice"))) { "couldn't keep a notice in $into" }
        filesIn(into).dropLast(MAX_KEPT).forEach(::delete)
    }

    /** The time in milliseconds, but always past the last one, so two notices in a millisecond keep their order. */
    @Synchronized
    private fun nextStamp(): Long {
        lastStamp = maxOf(clock(), lastStamp + 1)
        return lastStamp
    }

    private fun read(from: File): List<QueuedNotice> {
        val (stale, fresh) = filesIn(from).partition { clock() - stampOf(it) > MAX_AGE_MS }
        stale.forEach(::delete)
        return fresh.filter { it.name.endsWith(".notice") }.map { QueuedNotice(it, it.readBytes()) }
    }

    /** Oldest first, cut-off writes too. */
    private fun filesIn(folder: File): List<File> = folder.listFiles().orEmpty().sortedBy { it.name }

    private fun stampOf(file: File): Long = checkNotNull(file.name.substringBefore('-').toLongOrNull()) { "not a notice: $file" }

    private fun delete(file: File) = check(file.delete() || !file.exists()) { "couldn't remove $file" }

    private fun safeName(workspaceId: String): String {
        require(workspaceId.isNotEmpty() && workspaceId.all { it in 'a'..'z' || it in '0'..'9' }) { "not a workspace id: $workspaceId" }
        return workspaceId
    }

    companion object {
        const val MAX_KEPT = 100
        private const val MAX_AGE_MS = 24 * 60 * 60 * 1000L
        private const val ARRIVED = "arrived"
        private const val WAITING = "waiting"
    }
}
