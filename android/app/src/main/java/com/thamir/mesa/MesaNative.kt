package com.thamir.mesa

/** JNI facade. Names map to Java_com_thamir_mesa_MesaNative_* Rust exports. */
object MesaNative {
    init {
        System.loadLibrary("mesa_daemon")
    }

    @JvmStatic
    external fun nativeStart(service: MesaService, dbPath: String): Boolean

    @JvmStatic
    external fun nativeStop()

    @JvmStatic
    external fun nativeAttachClient(): Long

    @JvmStatic
    external fun nativeOnMessage(frame: ByteArray): Boolean
}
