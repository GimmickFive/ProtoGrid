package app.protogrid.client.data

import android.content.Context
import androidx.work.Constraints
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.NetworkType
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.workDataOf
import java.util.concurrent.TimeUnit
import kotlin.math.max

/**
 * Schedules the per-subscription background refresh.
 *
 * WorkManager (not a UI coroutine) is what makes the refresh survive Doze,
 * process death and an app restart. [ProfileStore.dueSubscriptionIds] remains
 * the single source of truth for "is this subscription due"; the worker simply
 * refreshes the subscription it was scheduled for.
 */
object SubscriptionScheduler {
    const val KEY_SUB_ID = "sub_id"
    private const val TAG = "subscription-update"

    /** WorkManager's hard floor for periodic work. */
    private const val MIN_PERIOD_MINUTES = 15L

    fun sync(context: Context, forceReschedule: Boolean = false) {
        val existing = ProfileStore(context).subscriptions().filter { it.url.isNotBlank() }
        for (sub in existing) {
            if (sub.autoUpdate) {
                scheduleOne(context, sub, forceReschedule)
            } else {
                cancelOne(context, sub.id)
            }
        }
        // A subscription deleted while its worker is still queued leaves an
        // orphan; the worker itself no-ops when the id is no longer stored.
    }

    fun syncOne(context: Context, id: String, forceReschedule: Boolean = true) {
        val sub = ProfileStore(context).subscriptions().firstOrNull { it.id == id } ?: return
        if (sub.autoUpdate) {
            scheduleOne(context, sub, forceReschedule)
        } else {
            cancelOne(context, id)
        }
    }

    fun cancelOne(context: Context, id: String) {
        WorkManager.getInstance(context).cancelUniqueWork(workName(id))
    }

    private fun scheduleOne(
        context: Context,
        sub: SubscriptionInfo,
        forceReschedule: Boolean,
    ) {
        val intervalMinutes = max(MIN_PERIOD_MINUTES, sub.updateIntervalHours * 60)
        val intervalMillis = TimeUnit.MINUTES.toMillis(intervalMinutes)
        val lastUpdatedMillis = (sub.lastUpdated ?: 0L) * 1_000L
        var initialDelay = if (lastUpdatedMillis > 0L) {
            max(0L, lastUpdatedMillis + intervalMillis - System.currentTimeMillis())
        } else {
            0L
        }
        // Avoid a reschedule loop when a manual refresh lands exactly on the
        // boundary; WorkManager treats a 0 ms initial delay as "run now".
        if (forceReschedule && initialDelay < 5_000L) initialDelay = 5_000L

        val request = PeriodicWorkRequestBuilder<SubscriptionWorker>(
            intervalMinutes,
            TimeUnit.MINUTES,
        )
            .setConstraints(
                Constraints.Builder()
                    .setRequiredNetworkType(NetworkType.CONNECTED)
                    .build(),
            )
            .setInputData(workDataOf(KEY_SUB_ID to sub.id))
            .setInitialDelay(initialDelay, TimeUnit.MILLISECONDS)
            .addTag(TAG)
            .build()

        WorkManager.getInstance(context).enqueueUniquePeriodicWork(
            workName(sub.id),
            if (forceReschedule) {
                ExistingPeriodicWorkPolicy.REPLACE
            } else {
                ExistingPeriodicWorkPolicy.KEEP
            },
            request,
        )
    }

    private fun workName(id: String): String = "subscription-update-$id"
}
