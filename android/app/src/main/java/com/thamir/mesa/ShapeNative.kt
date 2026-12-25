package com.thamir.mesa

/** The way into `libmesa_shape.so`, for the `:shape` process only. */
object ShapeNative {
    init {
        System.loadLibrary("mesa_shape")
    }

    @JvmStatic
    external fun nativeServe(socketPath: String, dir: String): Int
}
