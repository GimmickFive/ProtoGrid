package app.protogrid.client.data

import android.Manifest
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import androidx.work.CoroutineWorker
import androidx.work.WorkerParameters
import app.protogrid.client.MainActivity
import app.protogrid.client.R
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/**
 * Refreshes one subscription in the background.
 *
 * The worker deliberately does not delete or reorder servers: a failed probe
 * must never silently destroy a profile the user paid for. It only replaces
 * the subscription's server list, which is the same operation as the manual
 * refresh button.
 */
class SubscriptionWorker(
    appContext: Context,
    params: WorkerParameters,
) : CoroutineWorker(appContext, params) {
    override suspend fun doWork(): Result {
        val id = inputData.getString(SubscriptionScheduler.KEY_SUB_ID) ?: return Result.success()
        val store = ProfileStore(applicationContext)
        val sub = store.subscriptions().firstOrNull { it.id == id } ?: return Result.success()
        if (!sub.autoUpdate) return Result.success()

        val result = withContext(Dispatchers.IO) {
            // Different subscriptions can be scheduled at the same time; the
            // store rewrites one shared JSON document, so updates must not
            // interleave.
            updateLock.withLock { store.refreshSubscription(id) }
        }
        if (sub.notifyUpdates) {
            if (result.errors.isEmpty()) {
                notify(
                    title = "ProtoGrid: подписка обновлена",
                    text = "«${sub.name}» — ${result.added} серверов",
                )
            } else {
                notify(
                    title = "ProtoGrid: ошибка обновления",
                    text = "«${sub.name}»: ${result.errors.first()}",
                )
            }
        }
        // Do not retry immediately: refreshSubscription already stored
        // last_error, and the next periodic run is the natural retry.
        return Result.success()
    }

    private fun notify(title: String, text: String) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            ContextCompat.checkSelfPermission(
                applicationContext,
                Manifest.permission.POST_NOTIFICATIONS,
            ) != PackageManager.PERMISSION_GRANTED
        ) {
            return
        }
        ensureChannel(applicationContext)
        val intent = Intent(applicationContext, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val pending = PendingIntent.getActivity(
            applicationContext,
            NOTIFICATION_ID,
            intent,
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val notification = NotificationCompat.Builder(applicationContext, CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_stat_vpn)
            .setContentTitle(title)
            .setContentText(text)
            .setStyle(NotificationCompat.BigTextStyle().bigText(text))
            .setContentIntent(pending)
            .setAutoCancel(true)
            .setPriority(NotificationCompat.PRIORITY_LOW)
            .build()
        runCatching {
            NotificationManagerCompat.from(applicationContext)
                .notify(NOTIFICATION_ID, notification)
        }
    }

    companion object {
        private const val CHANNEL_ID = "subscription_updates"
        private const val NOTIFICATION_ID = 0x5052
        private val updateLock = Mutex()

        fun ensureChannel(context: Context) {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
            val manager = context.getSystemService(NotificationManager::class.java) ?: return
            if (manager.getNotificationChannel(CHANNEL_ID) != null) return
            manager.createNotificationChannel(
                NotificationChannel(
                    CHANNEL_ID,
                    "Обновления подписок",
                    NotificationManager.IMPORTANCE_LOW,
                ).apply {
                    description = "Фоновое обновление серверов по расписанию"
                },
            )
        }
    }
}
