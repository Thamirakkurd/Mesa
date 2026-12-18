package com.thamir.mesa

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Log
import java.io.File
import java.io.FileOutputStream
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
    private const val SELFTEST_ALIAS = "__mesa_selftest__"
    private const val SELFTEST_SENTINEL = "mesa-selftest-sentinel"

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

    private sealed interface LoadOutcome {
        data class Loaded(val keys: Map<String, String>) : LoadOutcome
        data object Missing : LoadOutcome
        data object Failed : LoadOutcome
    }

    /** Outcome of [put]; [Failed] carries a user-facing reason (never a key). */
    sealed interface PutResult {
        data object Ok : PutResult
        data class Failed(val reason: String) : PutResult
    }

    private fun delete(file: File) {
        if (file.exists() && !file.delete()) Log.w(TAG, "cannot delete ${file.name}")
    }

    private fun loadOutcome(ctx: Context): LoadOutcome {
        val file = File(ctx.filesDir, FILE_NAME)
        if (!file.exists()) return LoadOutcome.Missing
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
            LoadOutcome.Loaded(result)
        } catch (err: Exception) {
            // Only the failure class is logged; key bytes are never printed.
            Log.w(TAG, "loadAll failed: ${err.javaClass.simpleName}")
            LoadOutcome.Failed
        }
    }

    /** Read every stored key; transient failures preserve the vault and return empty. */
    @Synchronized
    fun loadAll(ctx: Context): Map<String, String> = when (val outcome = loadOutcome(ctx)) {
        is LoadOutcome.Loaded -> outcome.keys
        LoadOutcome.Missing, LoadOutcome.Failed -> emptyMap()
    }

    /**
     * Full Device Self-Test probe: encrypt -> read -> delete a temporary
     * sentinel Keystore key ([SELFTEST_ALIAS]). Returns `null` on pass,
     * otherwise the failure class simple name (or `sentinel_mismatch`).
     * The sentinel value is never logged or returned, and the provider
     * vault file is never touched.
     */
    fun selfTest(): String? {
        val store = KeyStore.getInstance(KEYSTORE).apply { load(null) }
        try {
            if (store.containsAlias(SELFTEST_ALIAS)) store.deleteEntry(SELFTEST_ALIAS)
            val spec = KeyGenParameterSpec.Builder(
                SELFTEST_ALIAS,
                KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
            )
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build()
            val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE)
            generator.init(spec)
            val key = generator.generateKey()
            val cipher = Cipher.getInstance("AES/GCM/NoPadding")
            cipher.init(Cipher.ENCRYPT_MODE, key)
            val iv = cipher.iv
            val body = cipher.doFinal(SELFTEST_SENTINEL.toByteArray(Charsets.UTF_8))
            val reader = Cipher.getInstance("AES/GCM/NoPadding")
            reader.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(TAG_BITS, iv))
            val plain = reader.doFinal(body)
            if (!plain.contentEquals(SELFTEST_SENTINEL.toByteArray(Charsets.UTF_8))) {
                return "sentinel_mismatch"
            }
            return null
        } catch (err: Exception) {
            Log.w(TAG, "selfTest failed: ${err.javaClass.simpleName}")
            return err.javaClass.simpleName
        } finally {
            try {
                if (store.containsAlias(SELFTEST_ALIAS)) store.deleteEntry(SELFTEST_ALIAS)
            } catch (err: Exception) {
                Log.w(TAG, "selfTest cleanup failed: ${err.javaClass.simpleName}")
            }
        }
    }

    /** Store or remove one key, swapping a fully written temp file into place. */
    @Synchronized
    fun put(ctx: Context, providerId: String, apiKey: String): PutResult {
        val file = File(ctx.filesDir, FILE_NAME)
        val map = when (val outcome = loadOutcome(ctx)) {
            is LoadOutcome.Loaded -> outcome.keys.toMutableMap()
            LoadOutcome.Missing -> HashMap()
            LoadOutcome.Failed -> {
                if (file.exists()) {
                    Log.w(TAG, "put aborted: existing vault unreadable")
                    return PutResult.Failed(
                        "Existing key vault could not be decrypted. Reset keys in Settings to save new ones.",
                    )
                }
                HashMap()
            }
        }
        if (apiKey.isEmpty()) {
            map.remove(providerId)
        } else {
            map[providerId] = apiKey
        }
        if (map.isEmpty()) {
            delete(file)
            return PutResult.Ok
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
            // fsync before the rename: a crash must not leave a renamed but
            // empty/partial vault that then fails to decrypt forever.
            FileOutputStream(tmp).use { out ->
                out.write(record)
                out.flush()
                out.fd.sync()
            }
            if (!tmp.renameTo(file)) {
                Log.w(TAG, "rename failed")
                delete(tmp)
                return PutResult.Failed("Could not commit key vault file")
            }
            return PutResult.Ok
        } catch (err: Exception) {
            Log.w(TAG, "put failed: ${err.javaClass.simpleName}")
            delete(tmp)
            return PutResult.Failed("Key save failed: ${err.javaClass.simpleName}")
        }
    }

    /**
     * Delete the vault file, any leftover temp file and the Keystore key.
     * Only call this from an explicit user action ("Reset keys"): the keys
     * are unrecoverable afterwards.
     */
    @Synchronized
    fun resetVault(ctx: Context): Boolean {
        var ok = true
        val file = File(ctx.filesDir, FILE_NAME)
        val tmp = File(ctx.filesDir, TMP_NAME)
        try {
            if (file.exists() && !file.delete()) {
                Log.w(TAG, "cannot delete vault file")
                ok = false
            }
            if (tmp.exists() && !tmp.delete()) {
                Log.w(TAG, "cannot delete vault temp file")
                ok = false
            }
            val store = KeyStore.getInstance(KEYSTORE).apply { load(null) }
            if (store.containsAlias(ALIAS)) store.deleteEntry(ALIAS)
        } catch (err: Exception) {
            Log.w(TAG, "resetVault failed: ${err.javaClass.simpleName}")
            return false
        }
        return ok
    }
}
