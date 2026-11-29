package dev.shynewt.shyspace.features.onboarding

import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import androidx.compose.runtime.Composable
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.platform.InterceptPlatformTextInput
import androidx.compose.ui.platform.PlatformTextInputMethodRequest

/**
 * Text fields in [content] ask the keyboard not to learn what's typed: a link code mustn't turn
 * up later as a suggestion. Ascii with autocorrect off doesn't ask this on its own, and the
 * Password type that does would make TalkBack read the code as dots.
 */
@OptIn(ExperimentalComposeUiApi::class)
@Composable
internal fun KeyboardWithoutLearning(content: @Composable () -> Unit) {
    InterceptPlatformTextInput(
        interceptor = { request, nextHandler -> nextHandler.startInputMethod(withoutLearning(request)) },
        content = content,
    )
}

/** [request], with the keyboard told not to learn from it, and everything else it asks kept. */
internal fun withoutLearning(request: PlatformTextInputMethodRequest): PlatformTextInputMethodRequest =
    object : PlatformTextInputMethodRequest {
        override fun createInputConnection(outAttributes: EditorInfo): InputConnection {
            val connection = request.createInputConnection(outAttributes)
            outAttributes.imeOptions = outAttributes.imeOptions or EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
            return connection
        }
    }
