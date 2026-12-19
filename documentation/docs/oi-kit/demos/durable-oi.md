---
title: durable-oi
description: An oi-kit agent inside a Cloudflare Durable Object, with durable steering and crash recovery.
displayed_sidebar: oiKitSidebar
---

# durable-oi

Run an agent that survives being killed. durable-oi compiles oi-kit's agent
loop to WebAssembly and runs it inside a Cloudflare Durable Object, one object
per conversation. You can steer a turn while a tool or a model call is running,
stop it, or deliberately crash the isolate. The retried alarm then resumes the
turn from SQLite without losing a steering message or running a tool twice.

Built with **oi-kit**: `oi-kit-agent` and `oi-kit-provider-types`, the published
crates from crates.io with no forks or patches.

[Source](https://github.com/futurepaul/durable-oi) ·
[Watch the recording](https://github.com/futurepaul/durable-oi/blob/main/assets/demo.mp4)

## The clever bit

Steering is easy to lose. oi-kit's `SteerOperation` drains messages from an
in-memory queue while it runs: if the process dies after taking a message but
before saving it to the conversation, that message is gone.

durable-oi puts the queue behind a `SteerQueue` trait and changes the contract.
The operation never removes messages. It reads waiting entries and returns them
as effects tagged with `steer.queue_id`. A message leaves the queue in the same
SQLite transaction that saves it into the conversation, so both commit or
neither does. Queues that cannot share that transaction, such as an external
queue or a plain `VecDeque`, still get exactly-once delivery through idempotent
post-save cleanup and by filtering out ids already present in the saved
conversation.

The same persistence-first approach covers crashes. A Durable Object alarm that
is interrupted is retried in a fresh isolate. The new process rebuilds the
`StateMachine` from SQLite: a model call with no saved answer is called again, a
tool call that had started is reported to the model as interrupted and never
runs again, and a tool call that finished before its conversation effect was
saved replays its recorded result from the journal.

## How it works

1. `POST /c/<name>/chat` records the turn and its first user message in SQLite,
   then sets the Durable Object's alarm. It returns `409` while a turn is
   already running.
2. The `alarm()` handler builds the `StateMachine` and steps it live, with no
   replay and no Workflows. Each step's effects are committed in a single
   `transactionSync`, and every pass reloads the session from SQLite.
3. While the loop awaits the model or a tool, Durable Objects open the input
   gate across non-storage awaits, so the same object concurrently serves
   `steer`, `stop`, `crash`, and viewers' WebSockets through the Hibernation
   API.
4. If the isolate dies, Cloudflare retries the alarm and the turn continues from
   the database in a new process.

oi-kit supplies the state machine, inference runner, tool operation, and
conversation types. The host glue in
[`src/glue`](https://github.com/futurepaul/durable-oi/tree/main/src/glue) adds the
synchronous SQL seam, the SQLite store and journals, the durable
`SteerOperation`, an OpenAI-format provider, and the turn assembly.
[`src/worker`](https://github.com/futurepaul/durable-oi/tree/main/src/worker)
holds the Workers-only HTTP router, passphrase auth, Durable Object classes, and
UI, while
[`src/demo`](https://github.com/futurepaul/durable-oi/tree/main/src/demo)
contains a deterministic scripted model and toy tools.

## Run it yourself

The local setup runs under `wrangler dev` against `workerd`'s SQLite with a
scripted model, so no Cloudflare account is needed. You need Rust 1.95+, the
`wasm32-unknown-unknown` target, `worker-build`, `clang`, `llvm-ar`, and Node.js
20+.

```bash
git clone https://github.com/futurepaul/durable-oi.git
cd durable-oi
npm ci
printf 'PASSPHRASE=demo\n' > .dev.vars
npm run dev
```

Open `http://localhost:8787`, sign in with `demo`, and try:

```text
Start a task [[wait {"seconds": 6}]] [[now]]
```

While `wait` runs, steer it:

```text
Actually, note that I like tea [[note_write {"key": "drink", "value": "tea"}]]
```

The repository also includes host tests over rusqlite, with crash sweeps that
kill the process after every write of a turn, and an ignored Wrangler end-to-end
suite that boots real `workerd`:

```bash
cargo test
cargo test --test wrangler -- --ignored --nocapture
```

Deploying to Cloudflare needs an account, Workers AI, and a `PASSPHRASE` secret;
see the [README](https://github.com/futurepaul/durable-oi#deploy-on-cloudflare)
for the deploy steps.
