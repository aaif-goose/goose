---
title: Operations
description: Compose agent behavior from operations, with a worked example and an inventory of existing implementations.
displayed_sidebar: oiKitSidebar
---

# Operations

An operation is a unit of agent behavior. It looks at the current session and
conversation, decides whether it has work to do, and returns effects or yields
control to the caller. The state machine decides when to ask it; the runtime
decides how its effects are stored.

This is broader than a tool. A tool is a capability the model can request, such
as reading a file. An operation decides how the agent proceeds: execute a
pending tool call, require approval, add project context, compact the history,
or stop after a budget is reached. Some operations also provide tools or prompt
content to inference.

## The operation contract

Implement `Operation<S, E>` for your session type `S` and effect type `E`. Its
main entry point, `run`, receives the loaded session, conversation, and emitter.
The result controls what the machine does next:

| Result helper           | Meaning                                                                       |
| ----------------------- | ----------------------------------------------------------------------------- |
| `not_applicable()`      | This operation has nothing to do; try the next step.                          |
| `applied(effects)`      | Apply these effects, reload the session, and start again from the first step. |
| `yielded()`             | Return control to the caller without adding effects.                          |
| `yielded_with(effects)` | Save these effects, then return control to the caller.                        |

Operations can implement `inference_tools` to advertise tools, `prompt_parts`
to contribute system-prompt sections, and `moim_parts` for context the request
preparer can place near the current turn. These contributions are collected
before inference, independently of which operation last applied. The request
preparer decides how to use them.

An `Inference` also implements `Operation`, but is placed in `Step::Inference`
so the machine calls its inference methods and gathers those contributions.
An ordinary operation does not have to call a model at all.

## Worked example: a turn budget

Suppose an application should allow at most three assistant turns for each
user request. Once the current tool results have been saved, it should hand
control back to the user instead of making another model call.

This example illustrates the `Operation` contract. For an application turn limit, use the reusable `oi_kit_agent::max_turns::MaxTurnsOperation` instead; its usage is shown after the example.

We can implement this without changing inference or the state machine. This
native Rust operation works with any session and any effect type that can
represent a `Message`:

```rust
use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::operation::{
    assistant_turn_count, ends_turn, messages_since_kickoff,
    not_applicable, yielded_with, Emitter, Operation, OperationResult,
};
use oi_kit_provider_types::conversation::{message::Message, Conversation};

struct TurnLimit {
    max_turns: u32,
}

#[async_trait]
impl<S, E> Operation<S, E> for TurnLimit
where
    S: Send + Sync,
    E: From<Message> + Send + 'static,
{
    fn name(&self) -> &'static str {
        "turn_limit"
    }

    async fn run(
        &self,
        _session: &S,
        conversation: &Conversation,
        emit: &Emitter,
    ) -> Result<OperationResult<E>> {
        let messages = messages_since_kickoff(conversation)?;
        if ends_turn(messages) || assistant_turn_count(messages) < self.max_turns {
            return not_applicable();
        }

        let message = Message::assistant()
            .with_text("I've reached this request's turn limit. Would you like me to continue?");
        yielded_with([emit.message(message).into()])
    }
}
```

`messages_since_kickoff` selects the current user request and the messages that
follow it. `assistant_turn_count` counts assistant message blocks, rather than
individual streamed chunks. The operation declines when the agent has already
finished naturally or is still within budget. Otherwise, it emits a visible
message and returns that same message as an effect to be saved before yielding.

Add it after the tool operation and before inference in your assembly:

```rust
let machine = StateMachine::new(
    vec![
        Step::Operation(Arc::new(tools)),
        Step::Operation(Arc::new(TurnLimit { max_turns: 3 })),
        Step::Inference(Arc::new(inference)),
    ],
    cancel,
);
```

Here `tools`, `inference`, and the runtime come from your agent assembly, as in
[Hello World](/docs/oi-kit/hello-world). The ordering is intentional: a tool request
from the third assistant turn still gets a response. After that response is
saved, the budget operation yields before a fourth inference call can start.
Putting the limit before tools would stop earlier but could leave unanswered
tool calls that need separate handling.

When the user sends a new message, it becomes the next kickoff and the count
starts again. No mutable counter needs to survive a restart. This is a limit
on assistant turns, not a dollar, token, or tool-call budget.

`MaxTurnsOperation` provides the reusable version, including budget context through `moim_parts`. Use it in place of the illustrative `TurnLimit`:

```rust
use oi_kit_agent::max_turns::MaxTurnsOperation;

let turn_limit = MaxTurnsOperation::new(3);
```

At exhaustion, it appends a user-visible `ResourceExhausted` error and yields. Your inference request preparer must render `moim_parts` for budget reminders to reach the model.

## Handle unclaimed tool calls {#unclaimed-tool-calls}

`InferenceRunner` answers calls to tools that were absent from the inference
request. A call can still reach the local handlers and go unanswered. For
example, `ToolOperation` skips a tool that was advertised but became unavailable
before execution. Without a fallback, the machine may yield with the call
unanswered or reach inference with only part of a batch answered.

If your application wants the model to recover from unclaimed local calls, add
`UnhandledToolCallsOperation` after every operation that can handle them and
before inference. This is the same order used by
[Hello World](/docs/oi-kit/hello-world):

```rust
use std::sync::Arc;

use oi_kit_agent::machine::{StateMachine, Step};
use oi_kit_agent::unhandled_tool_calls::UnhandledToolCallsOperation;

let machine = StateMachine::new(
    vec![
        Step::Operation(Arc::new(tools)),
        Step::Operation(Arc::new(UnhandledToolCallsOperation::new())),
        Step::Inference(Arc::new(inference)),
    ],
    cancel,
);
```

For example, if request `call_42` asks for `lookup_invoice` and no handler
answers it, the fallback saves an error tool response with ID `call_42` and text
`Tool 'lookup_invoice' is not available.` It leaves existing tool results
intact, so the next inference sees a response for each local call in the batch.

Put approval gates before the tool handlers and any external dispatch step
before the fallback. An operation that is waiting for approval or an external
result should yield so the fallback does not answer the pending call. The
fallback skips calls marked as already executed externally. Use the state
machine's cancellation token to stop the run and let it finalize interrupted
calls. If your host treats an unclaimed local call as a configuration error,
report that error from a host-specific operation in the fallback's place.

## Operations available today

### Reusable oi-kit components {#reusable-gdk-components}

These are public APIs in `oi-kit-agent`; your application supplies the required
tools, provider, or subagent runner:

| Component                                                                                                    | Purpose                                                                                                                        |
| ------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------ |
| [`ToolOperation`](https://docs.rs/oi-kit-agent/latest/oi_kit_agent/tool/struct.ToolOperation.html)             | Advertise and execute typed synchronous or asynchronous tools, or tools supplied dynamically by a `ToolProvider`.              |
| [`UnhandledToolCallsOperation`](#unclaimed-tool-calls)                                                        | Return an error for each unanswered local tool call after all eligible handlers run.                                           |
| [`SubagentOperation`](https://docs.rs/oi-kit-agent/latest/oi_kit_agent/subagent/struct.SubagentOperation.html) | Run requested subagent sessions through your `SubagentRunner`, deliver their updates, and handle concurrency and cancellation. |
| [`MaxTurnsOperation`](https://docs.rs/oi-kit-agent/latest/oi_kit_agent/max_turns/struct.MaxTurnsOperation.html) | Limit autonomous turns and contribute remaining-budget context. |
| [`ExitOnErrorOperation`](https://docs.rs/oi-kit-agent/latest/oi_kit_agent/exit_on_error/struct.ExitOnErrorOperation.html) | Mark the boundary after error recovery operations and yield when an unresolved error remains. |
| [`InferenceRunner`](https://docs.rs/oi-kit-agent/latest/oi_kit_agent/inference/struct.InferenceRunner.html)    | Prepare provider requests, stream inference, and return message and usage effects. Register it as an inference step.           |
| [`EmptyResponseOperation`](https://docs.rs/oi-kit-agent/latest/oi_kit_agent/empty_response/struct.EmptyResponseOperation.html) | Retry empty provider responses before exposing the failure. |
| [`SteerOperation`](https://docs.rs/oi-kit-agent/latest/oi_kit_agent/steer/struct.SteerOperation.html)          | Incorporate queued user guidance between model and tool turns. |
| [`SlashCommandOperation`](https://docs.rs/oi-kit-agent/latest/oi_kit_agent/slash_command/struct.SlashCommandOperation.html) | Run the command named by a kickoff message that starts with `/`, using the commands its operations offer. |
| [`BangCommandOperation`](https://docs.rs/oi-kit-agent/latest/oi_kit_agent/bang_command/struct.BangCommandOperation.html) | Turn a user message beginning with `!` into a call to a tool you name, without inference. |
| [`FinalOutputOperation`](https://docs.rs/oi-kit-agent/latest/oi_kit_agent/final_output/struct.FinalOutputOperation.html) | Offer a structured final output tool for the schema your `FinalOutputSchemaSource` returns, validate the model's answer, and remind the model to call it. |

### Operations in goose

goose composes a larger agent from the same interfaces. The following are
implementations in the goose application, **not stable, reusable oi-kit APIs**.
They depend on goose's session, configuration, extensions, and hooks. Use them
as examples of the behavior an operation can own, not as an import list for
your application.

| Operation                     | Purpose                                                                                           |
| ----------------------------- | ------------------------------------------------------------------------------------------------- |
| `ToolApprovalOperation`       | Inspect pending tool requests and record whether they can execute or need approval.               |
| `ToolExecutionOperation`      | Execute eligible extension tool calls, including tool hooks and streamed output.                  |
| `SkillOperation`              | Discover and load skills, contribute their context, and handle skill commands.                    |
| `RecipeOperation`             | Apply recipe instructions and handle recipe commands.                                             |
| `CompactionOperation`         | Compact conversation history automatically or through a command.                                  |
| `ToolPairCompactionOperation` | Summarize older tool request/response pairs to reduce context size.                               |
| `DoctorOperation`             | Run session diagnostics and provide repair context through `/doctor`.                             |
| `ProjectOperation`            | Contribute the selected project's instructions to the model request.                              |
| `RetryOperation`              | Evaluate recipe success checks and goal/grind continuation or retry behavior.                     |
| `StopHookOperation`           | Let configured stop hooks accept or block the end of a turn.                                      |
| `AutoEffortOperation`         | Select and record thinking effort for a turn when automatic effort selection is enabled.          |
| `StatusOperation`             | Report the current session, model, and usage through `/status`.                                   |

The [state machine builder](https://github.com/aaif-goose/goose/blob/main/crates/goose/src/agents/state_machine_builder.rs)
shows the main composition and ordering. The
[operation modules](https://github.com/aaif-goose/goose/tree/main/crates/goose/src/agents/state_machine)
contain the implementations; some operations are only active with the relevant
configuration or are invoked through command handlers.

## How and why to write your own

Write an operation when the application needs a rule or lifecycle step that
should not depend on the model choosing the right tool. Examples include
enforcing a spending limit, waiting for an external event, validating a result,
or adding domain-specific context. If you only need a new capability that the
model may call, add a tool to `ToolOperation` instead.

Start with the condition under which your operation applies. Make its effects
change that condition, or yield, so it cannot keep selecting itself without
progress. Choose its position relative to the other steps: an approval gate
must precede tool execution, while our budget example deliberately follows it.

Keep durable decisions in the session, conversation metadata, or another store
loaded by the runtime. `set_message_meta` and `message_meta` can help mark what
an operation has already done. If a step holds received output across an await,
implement `finalize_cancellation` to return output that has not yet been saved.
Cancellation does not roll back external actions.

For a larger example, [GooseBusters](/docs/oi-kit/demos/goosebusters) uses custom
operations to coordinate a phone call. The full contract and result types are
in [`oi-kit-agent::operation`](https://docs.rs/oi-kit-agent/latest/oi_kit_agent/operation/).
