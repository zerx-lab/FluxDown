package com.fluxdown.app.update

import android.app.job.JobInfo
import android.app.job.JobParameters
import android.app.job.JobScheduler
import android.app.job.JobService
import android.content.ComponentName
import android.content.Context
import com.fluxdown.app.host.domain
import com.fluxdown.app.host.host
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch

/**
 * 每 24 小时一次的后台检查：检查，条件允许时下载，然后通知。从不安装。
 * 不跨重启保留（不需要 `RECEIVE_BOOT_COMPLETED`），进程启动时由 [sync] 重新登记。
 */
class UpdateCheckJobService : JobService() {
    private var running: Job? = null

    override fun onStartJob(params: JobParameters): Boolean {
        running = host.scope.launch {
            try {
                domain<UpdateDomain>().updates.backgroundCheck()
            } finally {
                jobFinished(params, false)
            }
        }
        return true
    }

    /** 条件不再满足或超时：放弃等待并要求重试；没下载完的部分下次续传。 */
    override fun onStopJob(params: JobParameters): Boolean {
        running?.cancel()
        return true
    }

    companion object {
        private const val JOB_ID = 3101
        private const val PERIOD_MS = 24L * 60 * 60 * 1000

        /** 按「自动检查」开关登记或取消；已登记时不重排，避免重置周期。 */
        fun sync(context: Context, autoCheck: Boolean) {
            val scheduler = context.getSystemService(JobScheduler::class.java)
            if (!autoCheck) {
                scheduler.cancel(JOB_ID)
                return
            }
            if (scheduler.getPendingJob(JOB_ID) != null) return
            scheduler.schedule(
                JobInfo.Builder(JOB_ID, ComponentName(context, UpdateCheckJobService::class.java))
                    .setPeriodic(PERIOD_MS)
                    .setRequiredNetworkType(JobInfo.NETWORK_TYPE_ANY)
                    .setRequiresBatteryNotLow(true)
                    .setPersisted(false)
                    .build(),
            )
        }
    }
}
