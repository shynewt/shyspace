package dev.shynewt.shyspace.features

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.material3.MaterialTheme
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.graphics.toPixelMap
import androidx.compose.ui.test.captureToImage
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithText
import dev.shynewt.shyspace.features.home.HomeScreen
import dev.shynewt.shyspace.features.home.HomeState
import dev.shynewt.shyspace.ui.theme.ShyTheme
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
@GraphicsMode(GraphicsMode.Mode.NATIVE)
class OpenFailedColoursTest {
    @get:Rule
    val compose = createComposeRule()

    @Test
    fun theTitleReadsLightOnTheDarkTheme() {
        compose.setContent {
            ShyTheme(isDark = true) {
                // The app's screens sit on the theme's background.
                Box(Modifier.fillMaxSize().background(MaterialTheme.colorScheme.background)) {
                    HomeScreen(
                        state = HomeState.Failed("no device key"),
                        onOpenChannel = { _, _ -> },
                        onRetry = {},
                        onTryAgain = {},
                        onRemoveFromDevice = {},
                        bottomBar = {},
                        noWorkspaceContent = {},
                    )
                }
            }
        }

        val title = compose.onNodeWithText("Couldn't open your workspaces").captureToImage().toPixelMap()
        val lightest = (0 until title.width).maxOf { x -> (0 until title.height).maxOf { y -> title[x, y].luminance() } }
        assertTrue("the title's lightest pixel has luminance $lightest", lightest > 0.5f)
    }
}
