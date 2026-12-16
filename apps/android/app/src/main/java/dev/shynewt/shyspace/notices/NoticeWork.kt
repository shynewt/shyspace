package dev.shynewt.shyspace.notices

import android.content.Context
import android.util.Log
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.ExistingWorkPolicy
import androidx.work.ForegroundInfo
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.OutOfQuotaPolicy
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import androidx.work.workDataOf
import dev.shynewt.shyspace.ShyspaceApplication
import java.util.concurrent.TimeUnit

/**
 * The work notices start, through WorkManager: run at once where Android allows (a push from a
 * high-priority message does), and one at a time per workspace, so a burst of notices makes few
 * syncs and none is judged twice.
 */
class NoticeWork(private val workManager: WorkManager) : NoticeQueue, BackgroundChecks {
    override fun judgeArrived(workspaceId: String) = enqueue<JudgeArrivedWorker>("arrived-$workspaceId", workspaceId)

    override fun syncAndCheck(workspaceId: String) = enqueue<SyncAndCheckWorker>("sync-$workspaceId", workspaceId)

    private inline fun <reified W : CoroutineWorker> enqueue(name: String, workspaceId: String) {
        val request = OneTimeWorkRequestBuilder<W>()
            .setExpedited(OutOfQuotaPolicy.RUN_AS_NON_EXPEDITED_WORK_REQUEST)
            .setInputData(workDataOf(WORKSPACE to workspaceId))
            .build()
        workManager.enqueueUniqueWork(name, ExistingWorkPolicy.APPEND_OR_REPLACE, request)
    }

    override fun every(minutes: Long) {
        val request = PeriodicWorkRequestBuilder<BackgroundCheckWorker>(minutes, TimeUnit.MINUTES)
            .setConstraints(Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).build())
            .build()
        workManager.enqueueUniquePeriodicWork(BACKGROUND_CHECK, ExistingPeriodicWorkPolicy.UPDATE, request)
    }

    override fun stop() {
        workManager.cancelUniqueWork(BACKGROUND_CHECK)
    }

    companion object {
        const val WORKSPACE = "workspace"
        private const val BACKGROUND_CHECK = "background-check"
    }
}

/** How long a sync a notice asked for may take: the push keeps the phone awake for little more. */
private const val NOTICE_SYNC_MS = 20_000L

/** A background check runs in Android's maintenance window and can take longer. */
private const val BACKGROUND_SYNC_MS = 60_000L

abstract class NoticeWorker(context: Context, parameters: WorkerParameters) : CoroutineWorker(context, parameters) {
    protected val app get() = applicationContext as ShyspaceApplication

    protected val workspaceId: String
        get() = checkNotNull(inputData.getString(NoticeWork.WORKSPACE)) { "notice work always names its workspace" }

    override suspend fun getForegroundInfo(): ForegroundInfo = app.notifications.checkingInBackground()
}

class JudgeArrivedWorker(context: Context, parameters: WorkerParameters) : NoticeWorker(context, parameters) {
    override suspend fun doWork(): Result {
        app.noticeHandling.judgeArrived(workspaceId)
        return Result.success()
    }
}

class SyncAndCheckWorker(context: Context, parameters: WorkerParameters) : NoticeWorker(context, parameters) {
    override suspend fun doWork(): Result {
        app.noticeHandling.syncAndCheck(workspaceId, NOTICE_SYNC_MS)
        return Result.success()
    }
}

/**
 * Keeps the registrations current, then syncs every workspace that opened and shows what it
 * brought. One that didn't open is left to Home, which says why.
 */
class BackgroundCheckWorker(context: Context, parameters: WorkerParameters) : CoroutineWorker(context, parameters) {
    override suspend fun doWork(): Result {
        val app = applicationContext as ShyspaceApplication
        app.pushSetup.checkInBackground(BACKGROUND_SYNC_MS) { reason -> Log.w(NOTICES_LOG_TAG, "a background check failed: $reason") }
        return Result.success()
    }
}
