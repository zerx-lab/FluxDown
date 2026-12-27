package com.fluxdown.core.media

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class AvatarFormatTest {
    /** 每个字符是一个字节。 */
    private fun uploadable(header: String) = AvatarFormat.isUploadable((header + "\u0000".repeat(16)).toByteArray(Charsets.ISO_8859_1))

    @Test
    fun formatsTheAgentDecodesAreKept() {
        assertTrue(uploadable("\u0089PNG\r\n\u001A\n"))
        assertTrue(uploadable("\u00FF\u00D8\u00FF\u00E1"))
        assertTrue(uploadable("RIFF\u0010\u0000\u0000\u0000WEBPVP8 "))
        assertTrue(uploadable("GIF87a"))
        assertTrue(uploadable("GIF89a"))
        assertTrue(uploadable("BM"))
    }

    @Test
    fun otherImagesNeedConversion() {
        assertFalse(uploadable("\u0000\u0000\u0000\u0018ftypheic"))
        assertFalse(uploadable("\u0000\u0000\u0000\u0018ftypmif1"))
        assertFalse(uploadable("\u0000\u0000\u0000\u001Cftypavif"))
        assertFalse(uploadable("II*\u0000"))
    }

    @Test
    fun containerNameAloneIsNotEnough() {
        // RIFF 也用于 WAV 与 AVI。
        assertFalse(uploadable("RIFF\u0010\u0000\u0000\u0000WAVEfmt "))
        assertFalse(AvatarFormat.isUploadable("RIFF".toByteArray()))
        assertFalse(AvatarFormat.isUploadable(byteArrayOf(0xFF.toByte(), 0xD8.toByte())))
        assertFalse(AvatarFormat.isUploadable(ByteArray(0)))
    }
}
