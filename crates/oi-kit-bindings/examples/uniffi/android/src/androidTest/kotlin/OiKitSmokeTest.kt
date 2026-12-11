import androidx.test.ext.junit.runners.AndroidJUnit4
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.oi_kit.providers.openai.defaultModel
import org.oi_kit.providers.openai.provider

@RunWith(AndroidJUnit4::class)
class OiKitSmokeTest {
    @Test
    fun callsIntoNativeLibrary() {
        assertTrue(defaultModel().isNotBlank())
        assertEquals("openai", provider("not-a-real-key").name())
    }
}
