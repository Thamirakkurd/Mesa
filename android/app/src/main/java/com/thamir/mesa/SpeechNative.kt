package com.thamir.mesa

/**
 * JNI facade for the isolated `:speech` worker process.
 * Names map to `Java_com_thamir_mesa_SpeechNative_*` exports in `libmesa_speech.so`.
 */
object SpeechNative {
    init {
        System.loadLibrary("mesa_speech")
    }

    @JvmStatic
    external fun nativeServe(
        socketPath: String,
        dir: String,
        backend: String,
        test: Boolean,
    ): Int
}
