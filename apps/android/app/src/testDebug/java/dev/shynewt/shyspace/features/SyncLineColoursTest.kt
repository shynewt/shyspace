package dev.shynewt.shyspace.features

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.toPixelMap
import androidx.compose.ui.test.captureToImage
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.v2.createComposeRule
import dev.shynewt.shyspace.features.home.HomeScreen
import dev.shynewt.shyspace.features.home.HomeState
import dev.shynewt.shyspace.features.sync.SyncLine
import dev.shynewt.shyspace.sampleChannel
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
class SyncLineColoursTest {
    @get:Rule
    val compose = createComposeRule()

    private var isDark by mutableStateOf(false)

    @Test
    fun aSyncProblemIsQuietNotRedInEitherTheme() {
        val state = HomeState.Ready(
            "w1",
            "Acme",
            channels = listOf(sampleChannel("general")),
            openFailures = emptyList(),
            syncLine = SyncLine.Problem("The bucket can't be reached."),
        )
        compose.setContent {
            ShyTheme(isDark = isDark) {
                Box(Modifier.fillMaxSize().background(MaterialTheme.colorScheme.background)) {
                    HomeScreen(state, onOpenChannel = { _, _ -> }, onRetry = {}, onTryAgain = {}, onRemoveFromDevice = {}, bottomBar = {}, noWorkspaceContent = {})
                }
            }
        }

        for (dark in listOf(false, true)) {
            isDark = dark
            val line = compose.onNode(hasText("Sync problem")).captureToImage().toPixelMap()
            val reddest = (0 until line.width).maxOf { x ->
                (0 until line.height).maxOf { y -> line[x, y].let { it.red - maxOf(it.green, it.blue) } }
            }
            assertTrue("the line's reddest pixel leads by $reddest with isDark = $dark", reddest < 0.2f)
        }
    }
}
