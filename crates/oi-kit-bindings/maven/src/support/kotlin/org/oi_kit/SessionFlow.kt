package org.oi_kit

import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow

public fun Session.submitFlow(prompt: String): Flow<SessionEvent> =
    submitFlow(listOf(MessageContent.Text(prompt)))

public fun Session.submitFlow(prompt: List<MessageContent>): Flow<SessionEvent> = flow {
    submit(prompt)
    while (true) {
        emit(nextEvent() ?: break)
    }
}
