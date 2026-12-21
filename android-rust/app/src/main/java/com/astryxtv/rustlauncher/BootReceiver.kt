package com.astryxtv.rustlauncher

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager

/**
 * Ensures Manticore Rust Launcher starts cleanly on TV cold-boot only when it is
 * the user's configured default HOME launcher.
 */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != Intent.ACTION_BOOT_COMPLETED) return
        try {
            val homeIntent = Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_HOME)
            val resolved = context.packageManager.resolveActivity(homeIntent, PackageManager.MATCH_DEFAULT_ONLY)
            if (resolved?.activityInfo?.packageName != context.packageName) return
            val launch = Intent(context, RustLauncherActivity::class.java).apply {
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                putExtra("astryx_from_boot", true)
            }
            context.startActivity(launch)
        } catch (_: Throwable) {
        }
    }
}
