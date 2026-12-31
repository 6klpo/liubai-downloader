package com.liubai.downloader

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Test
import javax.crypto.KeyGenerator

/**
 * 代理密码保险柜纯逻辑单测：AES-256-GCM 往返、随机 IV、篡改/错密钥返回 null，
 * proxy_url 拆/拼/脱敏。Keystore 本身（不可导出、硬件）只能真机验。
 */
class SecretVaultTest {

    private fun aes256Key() = KeyGenerator.getInstance("AES").apply { init(256) }.generateKey()

    @Test
    fun encryptDecryptRoundTrip() {
        val key = aes256Key()
        val stored = SecretVault.encryptWithKey(key, "p@ss:w0rd!密码")
        assertEquals("p@ss:w0rd!密码", SecretVault.decryptWithKey(key, stored))
    }

    @Test
    fun randomIvEachTime() {
        val key = aes256Key()
        val a = SecretVault.encryptWithKey(key, "same-password")
        val b = SecretVault.encryptWithKey(key, "same-password")
        assertNotEquals(a, b) // IV 随机，密文每次不同
        assertEquals("same-password", SecretVault.decryptWithKey(key, a))
        assertEquals("same-password", SecretVault.decryptWithKey(key, b))
    }

    @Test
    fun wrongKeyReturnsNullNotCrash() {
        val stored = SecretVault.encryptWithKey(aes256Key(), "secret")
        assertNull(SecretVault.decryptWithKey(aes256Key(), stored))
    }

    @Test
    fun tamperedReturnsNull() {
        val key = aes256Key()
        val stored = SecretVault.encryptWithKey(key, "secret")
        val tampered = stored.dropLast(4) + "AAAA"
        assertNull(SecretVault.decryptWithKey(key, tampered))
        assertNull(SecretVault.decryptWithKey(key, "not-a-valid-format"))
        assertNull(SecretVault.decryptWithKey(key, ""))
    }

    @Test
    fun proxyPasswordSplitStripJoinRedact() {
        val url = "http://user:p%40ss@127.0.0.1:7890"
        assertEquals("p%40ss", SecretVault.proxyPassword(url))
        assertEquals("http://user@127.0.0.1:7890", SecretVault.stripProxyPassword(url))
        assertEquals(url, SecretVault.withProxyPassword("http://user@127.0.0.1:7890", "p%40ss"))
        assertEquals("http://user:***@127.0.0.1:7890", SecretVault.redactProxy(url))
    }

    @Test
    fun proxyWithoutPasswordUnchanged() {
        val url = "socks5://127.0.0.1:1080"
        assertNull(SecretVault.proxyPassword(url))
        assertEquals(url, SecretVault.stripProxyPassword(url))
        assertEquals(url, SecretVault.redactProxy(url))
        assertEquals(url, SecretVault.withProxyPassword(url, "pass"))
    }

    @Test
    fun atSignInPathIsNotUserinfo() {
        // 路径/查询里的 @ 不许误认成 userinfo（旧版全串找最后一个 @）
        val url = "http://127.0.0.1:7890/a@b?x=1:2"
        assertNull(SecretVault.proxyPassword(url))
        assertEquals(url, SecretVault.stripProxyPassword(url))
        assertEquals(url, SecretVault.redactProxy(url))
        // 真 userinfo + 路径带 @：只动 authority 段
        val withPass = "http://user:pass@127.0.0.1:7890/a@b"
        assertEquals("pass", SecretVault.proxyPassword(withPass))
        assertEquals("http://user@127.0.0.1:7890/a@b",
            SecretVault.stripProxyPassword(withPass))
        assertEquals("http://user:***@127.0.0.1:7890/a@b",
            SecretVault.redactProxy(withPass))
    }

    @Test
    fun proxyUserOnlyNoPassword() {
        val url = "http://user@127.0.0.1:7890"
        assertNull(SecretVault.proxyPassword(url))
        assertEquals("http://user:pass@127.0.0.1:7890", SecretVault.withProxyPassword(url, "pass"))
    }
}
