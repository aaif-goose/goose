package org.oi_kit

import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow

private fun Session.turnFlow(start: suspend Session.() -> Unit): Flow<SessionEvent> = flow {
    start()
    while (true) {
        emit(nextEvent() ?: break)
    }
}

public fun Session.submitFlow(prompt: String): Flow<SessionEvent> =
    submitFlow(listOf(MessageContent.Text(prompt)))

public fun Session.submitFlow(prompt: List<MessageContent>): Flow<SessionEvent> =
    turnFlow { submit(prompt) }

public fun Session.submitMessageFlow(message: ConversationMessage): Flow<SessionEvent> =
    turnFlow { submitMessage(message) }

public fun Session.confirmToolFlow(
    toolCallId: String,
    permission: ToolPermission
): Flow<SessionEvent> = turnFlow { confirmTool(toolCallId, permission) }

public fun Session.resumeFlow(): Flow<SessionEvent> = turnFlow { resume() }
