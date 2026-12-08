package com.thamir.mesa

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Log
import java.io.File
import java.security.Key
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.spec.GCMParameterSpec
import org.json.JSONObject

/**
 * Provider API keys encrypted with a hardware-backed AndroidKeyStore AES key.
 *
 * The on-disk record is `[version:1][iv:12][ciphertext]` of a [JSONObject]
 * mapping provider id -> key. Keys never reach SQLite, logs or the WebView.
 */
object ProviderKeyStore {
    private const val TAG = "MesaKeys"
    private const val KEYSTORE = "AndroidKeyStore"
    private const val ALIAS = "mesa_provider_keys_v1"
    private const val FILE_NAME = "provider_keys.enc"
    private const val TMP_NAME = "provider_keys.tmp"
    private const val VERSION: Byte = 1
    private const val IV_BYTES = 12
    private const val TAG_BITS = 128

    /** Generate the AES-256/GCM key once, then reuse the stored handle. */
    private fun aesKey(): Key {
        val store = KeyStore.getInstance(KEYSTORE).apply { load(null) }
        if (store.containsAlias(ALIAS)) {
            val existing = store.getKey(ALIAS, null)
            if (existing != null) return existing
        }
        val spec = KeyGenParameterSpec.Builder(
            ALIAS,
            KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
        )
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .build()
        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE)
        generator.init(spec)
        return generator.generateKey()
    }

    private fun delete(file: File) {
        if (file.exists() && !file.delete()) Log.w(TAG, "cannot delete ${file.name}")
    }

    /** Read every stored key; a damaged record is dropped, never surfaced. */
    @Synchronized
    fun loadAll(ctx: Context): Map<String, String> {
        val file = File(ctx.filesDir, FILE_NAME)
        if (!file.exists()) return emptyMap()
        return try {
            val bytes = file.readBytes()
            require(bytes.size > 1 + IV_BYTES) { "short record" }
            require(bytes[0] == VERSION) { "bad version" }
            val iv = bytes.copyOfRange(1, 1 + IV_BYTES)
            val body = bytes.copyOfRange(1 + IV_BYTES, bytes.size)
            val cipher = Cipher.getInstance("AES/GCM/NoPadding")
            cipher.init(Cipher.DECRYPT_MODE, aesKey(), GCMParameterSpec(TAG_BITS, iv))
            val json = JSONObject(String(cipher.doFinal(body), Charsets.UTF_8))
            val result = HashMap<String, String>()
            val names = json.keys()
            while (names.hasNext()) {
                val id = names.next()
                val key = json.optString(id, "")
                if (key.isNotEmpty()) result[id] = key
            }
            result
        } catch (err: Exception) {
            // Only the failure class is logged; key bytes are never printed.
            Log.w(TAG, "loadAll failed: ${err.javaClass.simpleName}")
            delete(file)
            emptyMap()
        }
    }

    /** Store or remove one key, swapping a fully written temp file into place. */
    @Synchronized
    fun put(ctx: Context, providerId: String, apiKey: String) {
        val map = loadAll(ctx).toMutableMap()
        if (apiKey.isEmpty()) {
            map.remove(providerId)
        } else {
            map[providerId] = apiKey
        }
        val file = File(ctx.filesDir, FILE_NAME)
        if (map.isEmpty()) {
            delete(file)
            return
        }
        val tmp = File(ctx.filesDir, TMP_NAME)
        try {
            val json = JSONObject()
            for ((id, key) in map) json.put(id, key)
            val cipher = Cipher.getInstance("AES/GCM/NoPadding")
            cipher.init(Cipher.ENCRYPT_MODE, aesKey())
            val iv = cipher.iv
            require(iv.size == IV_BYTES) { "unexpected iv length" }
            val body = cipher.doFinal(json.toString().toByteArray(Charsets.UTF_8))
            val record = ByteArray(1 + iv.size + body.size)
            record[0] = VERSION
            System.arraycopy(iv, 0, record, 1, iv.size)
            System.arraycopy(body, 0, record, 1 + iv.size, body.size)
            tmp.writeBytes(record)
            if (!tmp.renameTo(file)) {
                Log.w(TAG, "rename failed")
                delete(tmp)
            }
        } catch (err: Exception) {
            Log.w(TAG, "put failed: ${err.javaClass.simpleName}")
            delete(tmp)
        }
    }
}
