package dev.shynewt.shyspace.notices

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import androidx.core.content.ContextCompat
import dev.shynewt.shyspace.R
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

private const val ICON_DP = 24
private const val PIXELS_PER_DP = 10

@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35])
class NotificationIconTest {
    /** The icon drawn [PIXELS_PER_DP] pixels to the dp: each pixel's colour, row by row. */
    private fun drawnIcon(): IntArray {
        val size = ICON_DP * PIXELS_PER_DP
        val icon = checkNotNull(ContextCompat.getDrawable(RuntimeEnvironment.getApplication(), R.drawable.ic_status_bar_logo))
        val bitmap = Bitmap.createBitmap(size, size, Bitmap.Config.ARGB_8888)
        icon.setBounds(0, 0, size, size)
        icon.draw(Canvas(bitmap))
        return IntArray(size * size).also { pixels -> bitmap.getPixels(pixels, 0, size, 0, 0, size, size) }
    }

    @Test
    fun theStatusBarIconIsWhiteAndFillsTheLiveAreaCentred() {
        val size = ICON_DP * PIXELS_PER_DP
        val pixels = drawnIcon()
        val shown = pixels.indices.filter { Color.alpha(pixels[it]) > 0 }
        assertTrue("only white, as Android tints it", shown.all { pixels[it] or 0xFF000000.toInt() == Color.WHITE })
        val columns = shown.map { it % size }
        val rows = shown.map { it / size }
        val left = columns.min() / PIXELS_PER_DP.toFloat()
        val right = (size - 1 - columns.max()) / PIXELS_PER_DP.toFloat()
        val top = rows.min() / PIXELS_PER_DP.toFloat()
        val bottom = (size - 1 - rows.max()) / PIXELS_PER_DP.toFloat()

        assertEquals("as wide as the 22 dp live area", 22f, ICON_DP - left - right, 0.25f)
        assertEquals("centred across", left, right, 0.2f)
        assertEquals("centred down", top, bottom, 0.2f)
    }
}
