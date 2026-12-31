package com.liubai.downloader

import android.content.Context
import android.os.Build
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * 代理密码保险柜（v0.2.10）：
 * - 密钥在 Android Keystore 里生成 AES-256-GCM、不可导出（硬件支持时进安全硬件）；
 * - 每次加密用系统随机 IV，IV 随密文一起存（格式 base64(iv):base64(密文)）；
 * - 密文存独立 SharedPreferences「blankdown_secrets」，已在备份规则里排除
 *   （res/xml/backup_rules.xml + data_extraction_rules.xml；且 allowBackup 本就是 false）——
 *   密钥带不走，密文恢复到新机也解不开，干脆不备份；
 * - 解密失败（换机/密钥失效/数据损坏）返回 null，界面让用户重填，绝不崩；
 * - 旧明文迁移：核心设置里读到带密码的 proxy_url 时，密码进保险柜，
 *   之后保存设置时带 proxy_url_runtime_only 标记请核心只在内存用、落盘脱敏
 *   （核心侧契约见汇报；旧核心忽略该标记时密码仍会进核心设置文件）。
 *
 * 纯逻辑部分（加解密往返、proxy_url 拆/拼/脱敏）不依赖安卓 API，可 JVM 单测；
 * Keystore 本身只能真机验。
 */
object SecretVault {
    private const val PREFS = "blankdown_secrets"
    private const val KEY_PROXY_PASSWORD = "proxy_password_enc"
    private const val KEY_ALIAS = "blankdown_proxy_password"
    private const val TRANSFORMATION = "AES/GCM/NoPadding"
    private const val GCM_TAG_BITS = 128

    // ---------- 纯逻辑（可单测） ----------

    /** 用给定密钥加密，返回 base64(iv):base64(密文)。IV 由 Cipher 随机生成。 */
    fun encryptWithKey(key: SecretKey, plain: String): String {
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, key)
        val iv = cipher.iv
        val ct = cipher.doFinal(plain.toByteArray(Charsets.UTF_8))
        return encodeB64(iv) + ":" + encodeB64(ct)
    }

    /** 解密 encryptWithKey 的产物；格式不对/密钥不对/被篡改一律返回 null，不抛。 */
    fun decryptWithKey(key: SecretKey, stored: String): String? = try {
        val parts = stored.split(":")
        if (parts.size != 2) {
            null
        } else {
            val iv = decodeB64(parts[0])
            val ct = decodeB64(parts[1])
            val cipher = Cipher.getInstance(TRANSFORMATION)
            cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(GCM_TAG_BITS, iv))
            String(cipher.doFinal(ct), Charsets.UTF_8)
        }
    } catch (e: Exception) {
        null
    }

    private fun encodeB64(bytes: ByteArray): String =
        if (isAndroidRuntime()) {
            Base64.encodeToString(bytes, Base64.NO_WRAP)
        } else {
            java.util.Base64.getEncoder().encodeToString(bytes)
        }

    private fun decodeB64(text: String): ByteArray =
        if (isAndroidRuntime()) {
            Base64.decode(text, Base64.NO_WRAP)
        } else {
            java.util.Base64.getDecoder().decode(text)
        }

    /** JVM 单测里 android.util.Base64 是桩实现会抛，靠这个区分走 java.util.Base64。只判一次。 */
    private val androidRuntime: Boolean by lazy {
        try {
            Build.VERSION.SDK_INT > 0
        } catch (e: Throwable) {
            false
        }
    }

    private fun isAndroidRuntime(): Boolean = androidRuntime

    // ---------- proxy_url 拆 / 拼 / 脱敏（纯逻辑） ----------

    /** proxy_url 里 userinfo 的密码部分；没有密码返回 null。密码可含 @ 时取最后一个 @ 前的冒号后。 */
    fun proxyPassword(proxyUrl: String): String? {
        val userInfo = userInfoOf(proxyUrl) ?: return null
        val colon = userInfo.indexOf(':')
        if (colon < 0) return null
        return userInfo.substring(colon + 1).takeIf { it.isNotEmpty() }
    }

    /** 去掉密码：http://user:pass@host -> http://user@host；没密码原样返回。 */
    fun stripProxyPassword(proxyUrl: String): String {
        val (schemeEnd, at) = userInfoRange(proxyUrl) ?: return proxyUrl
        val userInfo = proxyUrl.substring(schemeEnd + 3, at)
        val colon = userInfo.indexOf(':')
        if (colon < 0) return proxyUrl
        return proxyUrl.substring(0, schemeEnd + 3) + userInfo.substring(0, colon) +
            proxyUrl.substring(at)
    }

    /** 把密码拼回脱敏后的 proxy_url：http://user@host + pass -> http://user:pass@host。 */
    fun withProxyPassword(strippedProxyUrl: String, password: String): String {
        if (password.isEmpty() || proxyPassword(strippedProxyUrl) != null) return strippedProxyUrl
        val (_, at) = userInfoRange(strippedProxyUrl) ?: return strippedProxyUrl
        return strippedProxyUrl.substring(0, at) + ":" + password + strippedProxyUrl.substring(at)
    }

    /** 展示/导出用脱敏：http://user:pass@host -> http://user:***@host。 */
    fun redactProxy(proxyUrl: String): String {
        val pass = proxyPassword(proxyUrl) ?: return proxyUrl
        val (schemeEnd, at) = userInfoRange(proxyUrl) ?: return proxyUrl
        val userInfo = proxyUrl.substring(schemeEnd + 3, at)
        val user = userInfo.substringBefore(':')
        return proxyUrl.substring(0, schemeEnd + 3) + user + ":***" + proxyUrl.substring(at)
            .also { check(pass.isNotEmpty()) }
    }

    /**
     * userinfo 在串里的范围 (schemeEnd, atIndex)：只在 authority 段里找 @。
     * 旧版全串找最后一个 @，路径/查询里带 @（如 http://host/a@b?x=1:2）
     * 会被误认成带密码的 userinfo，脱敏/剥除把路径砍坏。
     */
    private fun userInfoRange(proxyUrl: String): Pair<Int, Int>? {
        val schemeEnd = proxyUrl.indexOf("://")
        if (schemeEnd < 0) return null
        val rest = proxyUrl.substring(schemeEnd + 3)
        val authority = rest.substringBefore('/').substringBefore('?').substringBefore('#')
        val atInAuthority = authority.lastIndexOf('@')
        if (atInAuthority <= 0) return null
        return schemeEnd to (schemeEnd + 3 + atInAuthority)
    }

    private fun userInfoOf(proxyUrl: String): String? {
        val (schemeEnd, at) = userInfoRange(proxyUrl) ?: return null
        return proxyUrl.substring(schemeEnd + 3, at)
    }

    // ---------- Keystore + 存储（真机验） ----------

    // 密钥对象缓存：旧版每次加解密都重新打开 KeyStore 取密钥，服务每秒轮询
    // 设置时等于每秒走一遍 Keystore。密钥失效（改锁屏等）时操作会抛异常，
    // 调用方清缓存，下次重新取/生成。
    @Volatile private var cachedKey: SecretKey? = null

    // 已解密代理密码缓存（按密文对号）：密文没变就不再解密。
    // fetchSettings 每秒被服务轮询调用，旧版每秒 Keystore 解密一次。
    @Volatile private var cachedCipherText: String? = null
    @Volatile private var cachedPlainText: String? = null

    private fun keystoreKey(): SecretKey {
        cachedKey?.let { return it }
        val ks = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (ks.getEntry(KEY_ALIAS, null) as? KeyStore.SecretKeyEntry)?.let {
            cachedKey = it.secretKey
            return it.secretKey
        }
        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        val spec = KeyGenParameterSpec.Builder(
            KEY_ALIAS,
            KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
        )
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .setRandomizedEncryptionRequired(true) // 强制随机 IV，不许调用方自带
            .build()
        generator.init(spec)
        return generator.generateKey().also { cachedKey = it }
    }

    /** 存代理密码（空串 = 清除）。失败返回 false，调用方提示用户，不崩。 */
    fun storeProxyPassword(context: Context, password: String): Boolean = try {
        // 密码没变就不重复加密写盘（保存设置时每次都会走到这里）
        if (password.isNotEmpty() && password == cachedPlainText &&
            cachedCipherText != null
        ) {
            true
        } else {
            val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
            if (password.isEmpty()) {
                prefs.edit().remove(KEY_PROXY_PASSWORD).apply()
                cachedCipherText = null
                cachedPlainText = null
            } else {
                val cipherText = encryptWithKey(keystoreKey(), password)
                prefs.edit().putString(KEY_PROXY_PASSWORD, cipherText).apply()
                cachedCipherText = cipherText
                cachedPlainText = password
            }
            true
        }
    } catch (e: Exception) {
        cachedKey = null // 密钥可能已失效，下次重新取
        false
    }

    /**
     * 读代理密码：没存过返回 null；存过但解不开返回空串（界面据此让用户重填）。
     */
    fun loadProxyPassword(context: Context): String? {
        val stored = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
            .getString(KEY_PROXY_PASSWORD, null) ?: return null
        if (stored == cachedCipherText) return cachedPlainText ?: ""
        return try {
            val plain = decryptWithKey(keystoreKey(), stored)
            cachedCipherText = stored
            cachedPlainText = plain
            plain ?: ""
        } catch (e: Exception) {
            cachedKey = null
            ""
        }
    }

    fun clearProxyPassword(context: Context) {
        cachedCipherText = null
        cachedPlainText = null
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
            .edit().remove(KEY_PROXY_PASSWORD).apply()
    }
}
