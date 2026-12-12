import androidx.test.ext.junit.runners.AndroidJUnit4
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.oi_kit.Conversation
import org.oi_kit.ConversationEffect
import org.oi_kit.MessageRole
import org.oi_kit.ProviderModelConfig
import org.oi_kit.ProviderTool
import org.oi_kit.ScriptedReply
import org.oi_kit.Session
import org.oi_kit.SessionEvent
import org.oi_kit.SessionStore
import org.oi_kit.ToolHost
import org.oi_kit.defaultSteps
import org.oi_kit.providers.openai.provider
import org.oi_kit.scriptedProvider
import org.oi_kit.submitFlow

@RunWith(AndroidJUnit4::class)
class OiKitSmokeTest {
    @Test
    fun httpsRequestsReachTheProvider() = runBlocking {
        val rejected = runCatching { provider("not-a-real-key").listModels() }.exceptionOrNull()

        assertTrue("$rejected", rejected!!.message!!.contains("Incorrect API key"))
    }

    @Test
    fun kotlinToolResultReachesTheNextInference() = runBlocking {
        val contacts = object : ToolHost {
            override fun tools() = listOf(
                ProviderTool("find_contacts", "Find contacts by name", """{"type": "object"}"""),
            )

            override suspend fun callTool(name: String, argumentsJson: String) =
                "$name found jasper@example.com for $argumentsJson"
        }
        val conversation = Conversation(emptyList())
        val store = object : SessionStore {
            override suspend fun load() = conversation

            override suspend fun apply(effects: List<ConversationEffect>) =
                effects.forEach(conversation::apply)
        }
        val provider = scriptedProvider(
            listOf(
                ScriptedReply.ToolCall("find_contacts", """{"name":"Jasper"}"""),
                ScriptedReply.EchoToolResults,
            ),
        )
        val session = Session(
            store,
            defaultSteps(provider, ProviderModelConfig("scripted"), "You are a test.", contacts),
        )

        val events = session.submitFlow("email Jasper").toList()

        assertEquals(
            """find_contacts found jasper@example.com for {"name":"Jasper"}""",
            events.filterIsInstance<SessionEvent.Text>().joinToString("") { it.text },
        )
        assertEquals(
            listOf(MessageRole.USER, MessageRole.ASSISTANT, MessageRole.TOOL, MessageRole.ASSISTANT),
            conversation.messages().map { it.role() },
        )
    }
}
