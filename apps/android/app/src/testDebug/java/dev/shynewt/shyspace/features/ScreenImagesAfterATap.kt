package dev.shynewt.shyspace.features

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.isDialog
import com.github.takahirom.roborazzi.captureScreenRoboImage
import dev.shynewt.shyspace.core.Removal
import dev.shynewt.shyspace.ui.theme.ShyTheme
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/** The screens only a tap reaches, as pictures in both themes, beside [ScreenImages]. */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w412dp-h892dp-xxhdpi")
class ScreenImagesAfterATap {
    @get:Rule
    val compose = createComposeRule()

    @Test
    fun homeRemoved() {
        var isDark by mutableStateOf(false)
        compose.setContent {
            ShyTheme(isDark = isDark) {
                Box(Modifier.fillMaxSize().background(MaterialTheme.colorScheme.background)) { RemovedHome(Removal.PHONE_REMOVED) }
            }
        }
        compose.onNodeWithText("Keep reading").performClick()
        compose.onAllNodes(isDialog()).assertCountEquals(0)

        for (theme in listOf("light", "dark")) {
            isDark = theme == "dark"
            // The card fades in, and a capture shows only frames already drawn.
            compose.mainClock.advanceTimeBy(1_000)
            compose.waitForIdle()
            captureScreenRoboImage("build/outputs/roborazzi/home-removed-$theme.png")
        }
    }
}
