package com.thamir.mesa

import android.app.Activity
import android.content.Context
import android.net.Uri
import android.util.Log
import androidx.browser.customtabs.CustomTabsIntent
import java.io.BufferedReader
import java.io.InputStreamReader
import java.net.InetAddress
import java.net.ServerSocket
import java.net.Socket
import java.net.URL
import java.net.URLEncoder
import java.nio.charset.StandardCharsets
import java.security.MessageDigest
import java.security.SecureRandom
import java.util.Base64
import javax.net.ssl.HttpsURLConnection
import org.json.JSONObject

/**
 * Google OAuth 2.0 + PKCE for Gemini, launched through a Custom Tab.
 *
 * The browser performs a one-shot loopback request to a socket owned by this
 * process; the HTML response deep-links back to `com.thamir.mesa://oauth/done`.
 * This is an OAuth redirect receiver only — it is not a transport and adds no
 * cleartext network security config to Mesa's own HTTP stack. Tokens are
 * written to the AndroidKeyStore-backed vault and the daemon's in-memory map,
 * never to SQLite or the WebView.
 */
object GoogleOAuth {
    private const val TAG = "MesaOAuth"
    private const val TOKEN_ENDPOINT = "https://oauth2.googleapis.com/token"
    private const val SCOPE =
        "openid email https://www.googleapis.com/auth/cloud-platform " +
            "https://www.googleapis.com/auth/generative-language.retriever"
    private const val FIVE_MINUTES_MS = 5 * 60 * 1_000

    fun start(activity: Activity) {
        if (BuildConfig.GOOGLE_CLIENT_ID.isBlank()) return
        val verifier = base64Url(randomBytes(64))
        val challenge = base64Url(sha256(verifier.toByteArray(StandardCharsets.US_ASCII)))
        val state = base64Url(randomBytes(32))
        Thread {
            complete(activity.applicationContext, activity, verifier, challenge, state)
        }.apply { isDaemon = true }.start()
    }

    private fun complete(
        ctx: Context,
        activity: Activity,
        verifier: String,
        challenge: String,
        state: String,
    ) {
        try {
            val server = ServerSocket(0, 1, InetAddress.getByName("127.0.0.1"))
            server.soTimeout = FIVE_MINUTES_MS
            val redirectUri = "http://127.0.0.1:${server.localPort}"
            val authUri = authUri(redirectUri, challenge, state)
            activity.runOnUiThread {
                CustomTabsIntent.Builder().build().launchUrl(activity, authUri)
            }
            server.use { listener ->
                val client = listener.accept()
                client.use { connection -> finish(ctx, connection, state, verifier, redirectUri) }
            }
        } catch (err: Exception) {
            // Only the failure class is logged; no token or code is printed.
            Log.w(TAG, "Google sign-in failed: ${err.javaClass.simpleName}")
        }
    }

    private fun authUri(redirectUri: String, challenge: String, state: String): Uri =
        Uri.Builder()
            .scheme("https")
            .authority("accounts.google.com")
            .appendPath("o")
            .appendPath("oauth2")
            .appendPath("v2")
            .appendPath("auth")
            .appendQueryParameter("client_id", BuildConfig.GOOGLE_CLIENT_ID)
            .appendQueryParameter("redirect_uri", redirectUri)
            .appendQueryParameter("response_type", "code")
            .appendQueryParameter("scope", SCOPE)
            .appendQueryParameter("access_type", "offline")
            .appendQueryParameter("prompt", "consent")
            .appendQueryParameter("code_challenge", challenge)
            .appendQueryParameter("code_challenge_method", "S256")
            .appendQueryParameter("state", state)
            .build()

    private fun finish(
        ctx: Context,
        connection: Socket,
        state: String,
        verifier: String,
        redirectUri: String,
    ) {
        val line = BufferedReader(
            InputStreamReader(connection.getInputStream(), StandardCharsets.UTF_8),
        ).readLine().orEmpty()
        val target = line.split(" ").getOrNull(1).orEmpty()
        val query = Uri.parse("http://localhost$target")
        val code = query.getQueryParameter("code").orEmpty()
        val returnedState = query.getQueryParameter("state").orEmpty()
        if (code.isEmpty() || returnedState != state) {
            respond(connection, "Sign-in was cancelled or did not match.")
            return
        }
        respond(connection, "Signed in. You can close this tab.")
        val tokens = exchange(code, verifier, redirectUri)
        val json = JSONObject()
            .put("access_token", tokens.getString("access_token"))
            .put("refresh_token", tokens.optString("refresh_token", ""))
            .put(
                "expires_at_ms",
                System.currentTimeMillis() + tokens.getLong("expires_in") * 1_000L,
            )
            .put("email", emailFromIdToken(tokens.optString("id_token", "")))
            .toString()
        ProviderKeyStore.put(ctx, "gemini_oauth", json)
        MesaNative.nativeSetProviderKey("gemini_oauth", json)
    }

    private fun respond(socket: Socket, message: String) {
        val body = "<!doctype html><html><head><meta name='viewport' " +
            "content='width=device-width,initial-scale=1'><style>body{background:#0D0F10;" +
            "color:#ECEDEE;font-family:system-ui;display:flex;align-items:center;" +
            "justify-content:center;height:100vh;margin:0}</style></head><body>$message" +
            "<script>location.href='com.thamir.mesa://oauth/done'</script></body></html>"
        val bytes = body.toByteArray(StandardCharsets.UTF_8)
        val header = "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n" +
            "Content-Length: ${bytes.size}\r\nConnection: close\r\n\r\n"
        val out = socket.getOutputStream()
        out.write(header.toByteArray(StandardCharsets.UTF_8))
        out.write(bytes)
        out.flush()
    }

    private fun exchange(code: String, verifier: String, redirectUri: String): JSONObject {
        val connection = URL(TOKEN_ENDPOINT).openConnection() as HttpsURLConnection
        connection.requestMethod = "POST"
        connection.doOutput = true
        connection.setRequestProperty("Content-Type", "application/x-www-form-urlencoded")
        val form = listOf(
            "code" to code,
            "client_id" to BuildConfig.GOOGLE_CLIENT_ID,
            "client_secret" to BuildConfig.GOOGLE_CLIENT_SECRET,
            "redirect_uri" to redirectUri,
            "grant_type" to "authorization_code",
            "code_verifier" to verifier,
        ).joinToString("&") { (key, value) ->
            "${URLEncoder.encode(key, "UTF-8")}=${URLEncoder.encode(value, "UTF-8")}"
        }
        connection.outputStream.use { it.write(form.toByteArray(StandardCharsets.UTF_8)) }
        val status = connection.responseCode
        val stream = if (status in 200..299) connection.inputStream else connection.errorStream
        val text = stream?.bufferedReader(StandardCharsets.UTF_8)?.use { it.readText() }.orEmpty()
        if (status !in 200..299) throw IllegalStateException("token HTTP $status")
        return JSONObject(text)
    }

    /** Display-only claim; never treated as a credential. */
    private fun emailFromIdToken(idToken: String): String {
        val parts = idToken.split(".")
        if (parts.size < 2) return ""
        val payload = parts[1].replace('-', '+').replace('_', '/')
        val padded = payload + "=".repeat((4 - payload.length % 4) % 4)
        val decoded = Base64.getDecoder().decode(padded)
        return JSONObject(String(decoded, StandardCharsets.UTF_8)).optString("email", "")
    }

    private fun randomBytes(count: Int): ByteArray =
        ByteArray(count).also { SecureRandom().nextBytes(it) }

    private fun sha256(bytes: ByteArray): ByteArray =
        MessageDigest.getInstance("SHA-256").digest(bytes)

    private fun base64Url(bytes: ByteArray): String =
        Base64.getUrlEncoder().withoutPadding().encodeToString(bytes)
}
