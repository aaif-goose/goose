# oi-kit-local-inference

This crate provides built-in local inference for Goose and oi-kit through
`oi-kit-inference`. The current backend is MLX. Apple silicon builds use Metal. On supported x86-64 Linux and
Windows machines, build with the `cuda` feature. CUDA builds need the CUDA
toolkit and cuDNN 9, including the headers required for runtime kernel compilation.
Apple silicon builds target macOS 14 or newer and require Xcode 26.2 or newer
with the Metal compiler.

Enable `local-inference` on `oi-kit-providers` to use `LocalInferenceProvider`.
The optional `hf-hub` feature adds Hugging Face discovery, downloads, and cache
management. Models can also be loaded directly from a compatible GGUF file or
a SafeTensors checkpoint directory containing its configuration and tokenizer.
Goose leaves models loaded from user-owned paths outside its managed cache.

When loading a chat or decision model, the runtime selects weight residency based on
model requirements, backend support, and available memory. It reuses that plan
while the model is loaded.

The runtime applies the checkpoint's chat template or a custom inline Jinja
template. It streams text, reasoning, and native tool calls, and supports image
input on compatible models. Chat models must support native tool calling with the selected
template, including when a request supplies no tools.

The provider also implements `DecisionProvider`. Pass a decision checkpoint such
as `LiquidAI/d1-2B` in the request's `model` field to evaluate binary, choice,
and ordinal score questions. The model can be a cached repository ID or a
local checkpoint path with its calibration and tokenizer files.

To continue using llama.cpp, run `llama-server -m /path/to/model.gguf` and
configure an OpenAI-compatible provider in Goose with the server's base URL
(typically `http://localhost:8080/v1`) and the model ID from `/v1/models`.
