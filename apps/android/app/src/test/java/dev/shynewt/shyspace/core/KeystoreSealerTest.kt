package dev.shynewt.shyspace.core

import javax.crypto.AEADBadTagException
import javax.crypto.Cipher
import javax.crypto.spec.GCMParameterSpec
import javax.crypto.spec.SecretKeySpec
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Test

/** Sealed device keys stay on phones for good, so their layout must never change. */
class KeystoreSealerTest {
    private val key = SecretKeySpec(ByteArray(32) { it.toByte() }, "AES")
    private val account = "device-key-abc"
    private val secret = ByteArray(32) { 7 }

    @Test
    fun aSealedKeyIsItsNonceThenAesGcmBoundToItsAccount() {
        val sealed = KeystoreSealer.sealWith(key, account, secret.copyOf())

        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(128, sealed.copyOfRange(0, 12)))
        cipher.updateAAD(account.toByteArray(Charsets.UTF_8))
        assertArrayEquals(secret, cipher.doFinal(sealed, 12, sealed.size - 12))
        assertEquals(12 + 32 + 16, sealed.size)
    }

    @Test
    fun aKeySealedInThatLayoutOpens() {
        val nonce = ByteArray(12) { 1 }
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, key, GCMParameterSpec(128, nonce))
        cipher.updateAAD(account.toByteArray(Charsets.UTF_8))
        val sealed = nonce + cipher.doFinal(secret)

        assertArrayEquals(secret, KeystoreSealer.openWith(key, account, sealed))
        assertThrows(AEADBadTagException::class.java) { KeystoreSealer.openWith(key, "device-key-def", sealed) }
    }

    @Test
    fun theSealingKeyKeepsItsName() {
        assertEquals("shyspace-device-keys", KeystoreSealer.ALIAS)
    }
}
