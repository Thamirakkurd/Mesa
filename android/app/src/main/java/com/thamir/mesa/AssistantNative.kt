package com.thamir.mesa

import android.content.Context
import android.util.Log
import java.util.concurrent.Executor
import java.util.concurrent.Executors

/**
 * The one seam between the Android assistant shims and the Rust daemon: one
 * event, named by kind and keyed to the invocation it belongs to. Every command,
 * app list and launch answer crosses here as plain text. Kotlin decides nothing.
 */
fun interface AssistantNative {
    fun event(kind: String, invocation: String, payload: String)
}

/**
 * What the assistant shims take from their process: the native boundary and a
 * background executor for the work that must stay off the UI thread. The
 * application object may supply both; otherwise the production ones are used.
 * Nothing here changes behaviour. It only says where the calls go.
 */
interface AssistantHost {
    val native: AssistantNative
    val executor: Executor
}

/** The host of a normal install: events go to the Rust daemon through JNI. */
object ProductionAssistantHost : AssistantHost {
    override val native: AssistantNative = AssistantNative { kind, invocation, payload ->
        AssistantEvents.deliver(kind, invocation, payload)
    }
    override val executor: Executor by lazy {
        Executors.newSingleThreadExecutor { runnable ->
            Thread(runnable, "mesa-assistant").apply { isDaemon = true }
        }
    }
}

/** The assistant host for a context: the application's, or the production one. */
fun Context.assistantHost(): AssistantHost =
    (applicationContext as? AssistantHost) ?: ProductionAssistantHost

/**
 * Delivers events to the daemon. An event that arrives before the daemon exists
 * (the first command after a cold start) waits in a small bounded queue, in
 * order, and is delivered when [MesaService] reports the daemon running.
 */
object AssistantEvents {
    private const val TAG = "MesaAssistant"
    private const val MAX_QUEUED = 32
    private val queue = ArrayDeque<Triple<String, String, String>>()

    @Synchronized
    fun deliver(kind: String, invocation: String, payload: String) {
        if (MesaService.running) {
            flushLocked()
            send(kind, invocation, payload)
        } else {
            if (queue.size >= MAX_QUEUED) queue.removeFirst()
            queue.addLast(Triple(kind, invocation, payload))
        }
    }

    /** Called once the daemon is running. */
    @Synchronized
    fun flush() = flushLocked()

    private fun flushLocked() {
        while (queue.isNotEmpty()) {
            val (kind, invocation, payload) = queue.removeFirst()
            send(kind, invocation, payload)
        }
    }

    private fun send(kind: String, invocation: String, payload: String) {
        try {
            MesaNative.nativeAssistantEvent(kind, invocation, payload)
        } catch (err: UnsatisfiedLinkError) {
            Log.w(TAG, "assistant event not delivered: ${err.javaClass.simpleName}")
        }
    }
}
