package dev.shynewt.shyspace.notices

import android.content.Context
import org.unifiedpush.android.connector.UnifiedPush
import org.unifiedpush.android.connector.data.ResolvedDistributor

/**
 * The distributor to deliver notices through, picked with no question asked: the saved one while
 * it is still installed, unless it is this app's own (Google's path) and another now exists;
 * otherwise the phone's default distributor, then other apps by package name, then this app's
 * own when Play services are there. Someone who installed a distributor did so to use it.
 */
fun pickDistributor(available: List<String>, ownPackage: String, saved: String?, phoneDefault: String?): String? {
    val others = available.filter { it != ownPackage }.sorted()
    if (saved != null && saved in available && !(saved == ownPackage && others.isNotEmpty())) return saved
    return phoneDefault?.takeIf { it in others }
        ?: others.firstOrNull()
        ?: ownPackage.takeIf { it in available }
}

/** The push distributors on this phone and the registrations with them. */
interface PushDistributors {
    /** This app's package: its own distributor, Google's path. */
    val ownPackage: String

    /** Installed distributors, this app's own included only while Play services are there. */
    fun available(): List<String>

    fun saved(): String?

    /** The phone's default distributor, if it names one. */
    fun phoneDefault(): String?

    /** Uses [distributor] from now on; the one before is told to forget this app. */
    fun save(distributor: String)

    fun register(instance: String, label: String, vapidKey: String)

    fun unregister(instance: String)
}

class UnifiedPushDistributors(private val context: Context) : PushDistributors {
    override val ownPackage: String = context.packageName

    override fun available(): List<String> = UnifiedPush.getDistributors(context)

    override fun saved(): String? = UnifiedPush.getSavedDistributor(context)

    override fun phoneDefault(): String? =
        (UnifiedPush.resolveDefaultDistributor(context) as? ResolvedDistributor.Found)?.packageName

    override fun save(distributor: String) = UnifiedPush.saveDistributor(context, distributor)

    override fun register(instance: String, label: String, vapidKey: String) =
        UnifiedPush.register(context, instance, label, vapidKey)

    override fun unregister(instance: String) = UnifiedPush.unregister(context, instance)
}
