# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.0-alpha.17](https://github.com/aaif-goose/goose/compare/oi-kit-v0.1.0-alpha.16...oi-kit-v0.1.0-alpha.17) - 2026-12-09

### Changed

- Switch Perplexity to the Agent API ([#13627](https://github.com/aaif-goose/goose/pull/13627))
- Default Anthropic to Claude Sonnet 5.5 ([#14126](https://github.com/aaif-goose/goose/pull/14126))
- Update rustls and prefer post-quantum key exchange ([#14115](https://github.com/aaif-goose/goose/pull/14115))
- Reduce embedded provider catalog data in lean builds ([#14117](https://github.com/aaif-goose/goose/pull/14117))

### Fixed

- *(providers)* send Z.AI thinking levels instead of token budgets ([#13805](https://github.com/aaif-goose/goose/pull/13805))
- Enable Chrono’s `now` feature explicitly so the crate builds standalone ([#14124](https://github.com/aaif-goose/goose/pull/14124))
- Default Groq to `openai/gpt-oss-120b` ([#13668](https://github.com/aaif-goose/goose/pull/13668))

## [0.1.0-alpha.16](https://github.com/aaif-goose/goose/compare/oi-kit-v0.1.0-alpha.15...oi-kit-v0.1.0-alpha.16) - 2026-11-25

### Fixed

- *(providers)* resolve Ollama Cloud model context window from the daemon ([#13152](https://github.com/aaif-goose/goose/pull/13152))
- *(providers)* update FriendliAI provider name, description, and docs link ([#13412](https://github.com/aaif-goose/goose/pull/13412))

### Other

- *(release)* bump version to 1.61.0 (minor) ([#13772](https://github.com/aaif-goose/goose/pull/13772))
- Fix Gemini API-key model discovery pagination ([#13670](https://github.com/aaif-goose/goose/pull/13670))

## [0.1.0-alpha.14](https://github.com/aaif-goose/goose/compare/gdk-v0.1.0-alpha.13...gdk-v0.1.0-alpha.14) - 2026-11-16

### Added

- *(live-voice)* configurable and per-start voice instructions ([#13375](https://github.com/aaif-goose/goose/pull/13375))
- *(live-voice)* configurable GPT-Live endpoint, model and key ([#13360](https://github.com/aaif-goose/goose/pull/13360))
- add AIHubMix declarative provider ([#12997](https://github.com/aaif-goose/goose/pull/12997))
- *(providers)* add RouterPlex declarative provider ([#13068](https://github.com/aaif-goose/goose/pull/13068))

### Fixed

- *(databricks)* drop thinking blocks bound to a different prefix ([#13551](https://github.com/aaif-goose/goose/pull/13551))
- *(databricks)* give Gemini tool calls unique ids ([#13483](https://github.com/aaif-goose/goose/pull/13483))
- *(providers)* refresh Vercel AI Gateway models from the API ([#13442](https://github.com/aaif-goose/goose/pull/13442))
- *(providers)* surface stream errors and premature completion ([#13226](https://github.com/aaif-goose/goose/pull/13226))
- *(databricks)* send Gemini thinking level and drop stream_options ([#13232](https://github.com/aaif-goose/goose/pull/13232))
- *(providers)* replace retired Spark X2 with Spark X2.5 in iflytek_astron ([#12772](https://github.com/aaif-goose/goose/pull/12772))
- *(providers)* replay OpenAI Responses reasoning across tool turns ([#13222](https://github.com/aaif-goose/goose/pull/13222))
- *(providers)* honor Retry-After on 429s mapped outside handle_status ([#12986](https://github.com/aaif-goose/goose/pull/12986))
- *(openrouter)* classify typed context_length_exceeded errors as context overflow ([#13154](https://github.com/aaif-goose/goose/pull/13154))
- *(openrouter)* resolve variant suffixes like :free and :nitro to the base model ([#12979](https://github.com/aaif-goose/goose/pull/12979))
- *(voice)* use system trust for WebSockets ([#13075](https://github.com/aaif-goose/goose/pull/13075))

### Other

- Add Lemonade as a provider ([#12920](https://github.com/aaif-goose/goose/pull/12920))
- *(release)* bump version to 1.57.0 (minor) ([#13161](https://github.com/aaif-goose/goose/pull/13161))

## [0.1.0-alpha.13](https://github.com/aaif-goose/goose/compare/gdk-v0.1.0-alpha.12...gdk-v0.1.0-alpha.13) - 2026-10-23

### Added

- add IO Intelligence provider ([#12795](https://github.com/aaif-goose/goose/pull/12795))

### Fixed

- *(providers)* request summarized thinking from Claude models ([#13029](https://github.com/aaif-goose/goose/pull/13029))
- *(databricks)* send the system prompt as system on the MLflow chat route ([#13057](https://github.com/aaif-goose/goose/pull/13057))
- *(databricks)* omit stream_options for Gemini model services ([#12675](https://github.com/aaif-goose/goose/pull/12675))
- fix stale models ([#13054](https://github.com/aaif-goose/goose/pull/13054))
- *(providers)* add missing GLM models to OpenCode Go and Zen ([#12057](https://github.com/aaif-goose/goose/pull/12057))
- *(openrouter)* use the context length OpenRouter reports ([#12853](https://github.com/aaif-goose/goose/pull/12853))
- *(openai)* send session id as prompt_cache_key on Responses requests ([#12420](https://github.com/aaif-goose/goose/pull/12420))

### Other

- Support provider-defined cache prices ([#12944](https://github.com/aaif-goose/goose/pull/12944))
- *(release)* bump version to 1.55.0 (minor) ([#12863](https://github.com/aaif-goose/goose/pull/12863))

## [0.1.0-alpha.12](https://github.com/aaif-goose/goose/compare/gdk-v0.1.0-alpha.11...gdk-v0.1.0-alpha.12) - 2026-10-13

### Added

- surface provider x-request-id on responses and errors ([#12587](https://github.com/aaif-goose/goose/pull/12587))
- add AIgateway declarative provider ([#12528](https://github.com/aaif-goose/goose/pull/12528))
- *(providers)* honor supports_vision declared on custom provider mo… ([#12769](https://github.com/aaif-goose/goose/pull/12769))
- Use live model metadata for OpenAI reasoning and prefer the Responses API ([#12568](https://github.com/aaif-goose/goose/pull/12568))

### Fixed

- *(openrouter)* do not set transforms field unconditionally ([#11374](https://github.com/aaif-goose/goose/pull/11374))
- *(anthropic)* forward unknown request_params to wire, mirroring openai engine ([#12720](https://github.com/aaif-goose/goose/pull/12720))

### Other

- detect vision support ([#12594](https://github.com/aaif-goose/goose/pull/12594))
- Run the GDK agent loop on wasm32 ([#12569](https://github.com/aaif-goose/goose/pull/12569))
- Add Meta Muse Code provider ([#11765](https://github.com/aaif-goose/goose/pull/11765))

## [0.1.0-alpha.11](https://github.com/aaif-goose/goose/compare/gdk-v0.1.0-alpha.10...gdk-v0.1.0-alpha.11) - 2026-09-28

### Added

- *(gdk)* add model discovery to the Provider API ([#12497](https://github.com/aaif-goose/goose/pull/12497))

### Fixed

- *(provider)* passing thinking effort to ollama models ([#12555](https://github.com/aaif-goose/goose/pull/12555))
- *(costs)* estimate through canonical provider aliases ([#11916](https://github.com/aaif-goose/goose/pull/11916))
- *(databricks_v2)* send Claude model services through the Anthropic route ([#12486](https://github.com/aaif-goose/goose/pull/12486))

## [0.1.0-alpha.10](https://github.com/aaif-goose/goose/compare/gdk-v0.1.0-alpha.9...gdk-v0.1.0-alpha.10) - 2026-09-24

### Added

- *(providers)* add Z.AI Coding Plan with streaming tool calls ([#12205](https://github.com/aaif-goose/goose/pull/12205))
- *(sdk)* allow OpenAI provider to accept a custom base URL ([#11868](https://github.com/aaif-goose/goose/pull/11868)) ([#11967](https://github.com/aaif-goose/goose/pull/11967))
- add Live voice conversations to the desktop app ([#12093](https://github.com/aaif-goose/goose/pull/12093))
- *(providers)* add EUrouter as a declarative provider ([#11619](https://github.com/aaif-goose/goose/pull/11619))
- *(acp)* scope Toolshim to custom providers ([#11414](https://github.com/aaif-goose/goose/pull/11414))

### Fixed

- *(gdk)* resolve vision support from the canonical catalog so tool result images reach the model ([#12440](https://github.com/aaif-goose/goose/pull/12440))
- *(providers)* rename deepseek-v4-flash to deepseek-flash ([#12269](https://github.com/aaif-goose/goose/pull/12269))
- *(providers)* classify many-image dimension limit errors as context length-exceeded ([#12208](https://github.com/aaif-goose/goose/pull/12208))
- *(providers)* drive pre-key model lists from the canonical registry ([#11475](https://github.com/aaif-goose/goose/pull/11475))
- fix Databricks GLM-5.3 and Kimi K3 reasoning effort ([#12079](https://github.com/aaif-goose/goose/pull/12079))
- *(anthropic)* preserved-thinking compliance for the provider layer ([#11836](https://github.com/aaif-goose/goose/pull/11836))
- send session ID header for OpenCode Go ([#11944](https://github.com/aaif-goose/goose/pull/11944))

### Other

- Add a decisions provider crate, with impls for openrouter and jev ([#12418](https://github.com/aaif-goose/goose/pull/12418))
- gpt-live API support ([#12011](https://github.com/aaif-goose/goose/pull/12011))

## [0.1.0-alpha.9](https://github.com/aaif-goose/goose/compare/gdk-v0.1.0-alpha.8...gdk-v0.1.0-alpha.9) - 2026-09-08

### Fixed

- *(security)* require HTTPS for Snowflake ([#11745](https://github.com/aaif-goose/goose/pull/11745))

### Other

- Support GPT-6 Astra models ([#11869](https://github.com/aaif-goose/goose/pull/11869))
