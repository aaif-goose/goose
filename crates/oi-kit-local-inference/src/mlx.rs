#[cfg(feature = "hf-hub")]
use std::collections::{HashMap, HashSet};

#[cfg(feature = "hf-hub")]
fn safetensors_shard(filename: &str) -> Option<(&str, u32, u32)> {
    let stem = filename.strip_suffix(".safetensors")?;
    let (indexed_name, total) = stem.rsplit_once("-of-")?;
    let (family, index) = indexed_name.rsplit_once('-')?;
    let index = index.parse().ok()?;
    let total = total.parse().ok()?;
    (index > 0 && index <= total).then_some((family, index, total))
}

#[cfg(feature = "hf-hub")]
pub(crate) fn snapshot_files_are_complete(
    filenames: &HashSet<&str>,
    index: Option<&serde_json::Value>,
) -> bool {
    let safetensors: Vec<_> = filenames
        .iter()
        .copied()
        .filter(|filename| filename.ends_with(".safetensors"))
        .collect();
    if safetensors.is_empty() {
        return false;
    }

    if let Some(index) = index {
        let Some(weight_map) = index.get("weight_map").and_then(|value| value.as_object()) else {
            return false;
        };
        let Some(expected): Option<HashSet<_>> =
            weight_map.values().map(|value| value.as_str()).collect()
        else {
            return false;
        };
        return !expected.is_empty()
            && expected.iter().all(|filename| {
                filename.ends_with(".safetensors") && filenames.contains(filename)
            });
    }

    let mut shard_groups = HashMap::new();
    for filename in safetensors {
        if let Some((family, index, total)) = safetensors_shard(filename) {
            let (expected_total, indices) = shard_groups
                .entry(family)
                .or_insert_with(|| (total, HashSet::new()));
            if *expected_total != total {
                return false;
            }
            indices.insert(index);
        }
    }

    shard_groups.values().all(|(total, indices)| {
        indices.len() == *total as usize && (1..=*total).all(|index| indices.contains(&index))
    })
}

pub(crate) const MLX_BACKEND_ID: &str = "mlx";

pub(crate) fn unavailable_reason() -> Option<&'static str> {
    (!cfg!(any(all(target_os = "macos", target_arch = "aarch64"), all(any(target_os = "linux", target_os = "windows"), target_arch = "x86_64", feature = "cuda")))).then_some("Built-in inference requires Apple silicon or an x86-64 Linux or Windows build with CUDA. For llama.cpp, connect llama-server as an OpenAI-compatible provider.")
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(
        any(target_os = "linux", target_os = "windows"),
        target_arch = "x86_64",
        feature = "cuda"
    )
))]
mod imp {
    use std::path::Path;
    use std::sync::mpsc;
    use std::thread::JoinHandle;
    use std::time::Instant;

    use base64::prelude::*;
    use oi_kit_inference::api::{
        inspect_artifact, ArtifactSource, ChatCapabilityRejection, ChatContentFormat,
        ChatInputPreparationError, ChatInputRequest, ChatMessage, ChatPart, ChatPreparationOptions,
        ChatToolCall, ChatToolDefinition, CompanionSelection, GenerationForecast,
        GenerationForecastError, GenerationForecastOptions, GenerationRequest as InferenceRequest,
        OutputMode, PlannedModel, PreparedChatGenerationSettings, PreparedTextModel,
        TextInspectionOptions, TextModelError, TextModelOptions,
    };
    use oi_kit_inference::runtime::chat::{NativeToolSupport, SemanticSupport, ToolChoice};
    use oi_kit_inference_backend_mlx::MlxBackendFactory;
    use oi_kit_inference_core::{
        DraftPlacementPlan, DraftingPlan, ExecutionPlan, GenerationCancellationToken,
        GenerationConfigOverrides, InspectionSeverity, RealizedDrafting, ResidencyPlan, RgbImage,
        SemanticEvent, TextSamplingStrategy,
    };
    use oi_kit_inference_text::tokenizer::ModelChatTemplate;
    use oi_kit_provider_types::conversation::message::{Message, MessageContent};
    use oi_kit_provider_types::conversation::token_usage::{
        DraftStats, ProviderStats, ProviderUsage, Usage,
    };
    use oi_kit_provider_types::errors::ProviderError;
    use oi_kit_provider_types::formats::openai;
    use oi_kit_provider_types::images::ImageFormat;
    use oi_kit_provider_types::request_log::LoggerHandleExt;
    use rmcp::model::{CallToolRequestParams, Tool};
    use serde_json::{json, Value};

    use crate::backend::LocalGenerationRequest;
    use crate::model::{ChatTemplate, ModelSettings, SamplingConfig, ToolCallingMode};
    use crate::tool_emulation::{
        build_emulator_tool_description, load_tiny_model_prompt, message_for_emulator_action,
        StreamingEmulatorParser, CODE_EXECUTION_TOOL,
    };
    use crate::{extract_text_content, ResolvedModelPaths, StreamSender};

    use oi_kit_inference_architectures::processor_plan::ArtifactArchitecturePlan;
    use oi_kit_inference_core::{
        BackendHardware, DevicePlan, ExecutionPlanBackendFactory, HardwareDeviceKind,
        HardwareDeviceProfile, Observed,
    };
    type Backend =
        <MlxBackendFactory as ExecutionPlanBackendFactory<ArtifactArchitecturePlan>>::Backend;
    type Drafter =
        <MlxBackendFactory as ExecutionPlanBackendFactory<ArtifactArchitecturePlan>>::Drafter;
    type Session = PlannedModel<
        Backend,
        <Backend as oi_kit_inference::api::TextSessionComposition>::Installed,
        RealizedDrafting<Drafter>,
    >;

    fn gpu(factory: &MlxBackendFactory) -> Result<HardwareDeviceProfile, ProviderError> {
        factory
            .discover_hardware()
            .map_err(error)?
            .backends
            .into_iter()
            .filter(|backend| backend.available && backend.backend == factory.backend_id())
            .flat_map(|backend| backend.devices)
            .filter(|device| device.kind == HardwareDeviceKind::Gpu)
            .min_by_key(|device| device.index)
            .ok_or_else(|| error("No supported MLX GPU was found"))
    }

    fn device_plan(factory: &MlxBackendFactory) -> Result<DevicePlan, ProviderError> {
        DevicePlan::new(factory.backend_id().as_str(), gpu(factory)?.id).map_err(error)
    }

    pub(crate) enum DecisionModel {
        Native(Box<dyn oi_kit_inference_architectures::decision_task::BoundDecisionModel>),
        Refinement(Box<Session>),
    }

    impl DecisionModel {
        pub(crate) fn load(path: &Path) -> Result<Self, ProviderError> {
            use oi_kit_inference_architectures::decision_task::{
                DecisionBackendFactory, DecisionMedia, PreparedDecisionModel,
            };
            let factory = MlxBackendFactory::default();
            let plan = ExecutionPlan::fully_resident(device_plan(&factory)?);
            let prepared = PreparedDecisionModel::discover(
                path,
                plan.media_companions(),
                None,
                DecisionMedia::default(),
                plan.max_cached_shards(),
                plan.prepared_checkpoint_cache(),
            )
            .map_err(error)?;
            if let Some(prepared) = prepared {
                let bound = factory
                    .bind_decision(prepared, plan.device(), Default::default(), false)
                    .map_err(error)?;
                Ok(Self::Native(bound))
            } else {
                let loaded = oi_kit_inference::api::LoadedModel::load_execution_plan(
                    &factory,
                    path,
                    &plan,
                    Default::default(),
                )
                .map_err(error)?;
                Ok(Self::Refinement(Box::new(loaded)))
            }
        }

        pub(crate) fn evaluate(
            &mut self,
            request: oi_kit_provider_types::decision::DecisionRequest,
        ) -> Result<oi_kit_provider_types::decision::DecisionResponse, ProviderError> {
            use oi_kit_inference::api::decision as native;
            use oi_kit_inference_architectures::decision_task::DecisionInput;
            let model = request.model.clone();
            let request = crate::decision::input(request);
            if request.questions.is_empty()
                || request.questions.iter().any(|q| q.id.trim().is_empty())
            {
                return Err(error(
                    "Decision requests require questions with nonempty identifiers",
                ));
            }
            let result = match self {
                Self::Native(bound) => {
                    let questions: Vec<_> = request
                        .questions
                        .iter()
                        .map(|q| q.question.clone())
                        .collect();
                    let mut progress = bound
                        .start(DecisionInput {
                            state: request.state.as_deref(),
                            media: &[],
                            questions: &questions,
                            spoken: &[],
                        })
                        .map_err(error)?;
                    let evaluation = loop {
                        if let Some(result) = progress.advance().map_err(error)? {
                            break result;
                        }
                        if progress.is_finished() {
                            return Err(error("Decision finished without a result"));
                        }
                    };
                    native::DecisionResponse {
                        answers: request
                            .questions
                            .into_iter()
                            .zip(evaluation.answers)
                            .map(|(q, answer)| native::DecisionResult {
                                id: q.id,
                                answer,
                                label_mass: None,
                            })
                            .collect(),
                        input_tokens: evaluation.input_tokens,
                        generated_tokens: evaluation.generated_tokens,
                        calibration_sha256: None,
                    }
                }
                Self::Refinement(loaded) => {
                    let target = loaded.model_mut();
                    target.reset().map_err(error)?;
                    native::evaluate_refinement(target, &request).map_err(error)?
                }
            };
            crate::decision::response(model, result)
        }
    }

    fn text_options(settings: &ModelSettings) -> Result<TextModelOptions, ProviderError> {
        let chat_template = match &settings.chat_template {
            ChatTemplate::Embedded => None,
            ChatTemplate::CustomInline { template } if !template.trim().is_empty() => {
                Some(ModelChatTemplate::Single(template.clone()))
            }
            ChatTemplate::CustomInline { .. } => return Err(error("Custom chat template is empty")),
            ChatTemplate::Builtin { .. } => return Err(error(
                "llama.cpp built-in template names are not supported by built-in local inference. Select the embedded template or supply a custom Jinja template."
            )),
        };
        Ok(TextModelOptions { chat_template })
    }

    #[cfg(feature = "hf-hub")]
    pub(crate) fn model_type_unsupported_reason(model_type: Option<&str>) -> Option<String> {
        oi_kit_inference_architectures::ModelKind::resolve_model_type(model_type?)
            .err()
            .map(|error| error.to_string())
    }

    pub(crate) fn validate_model_directory(path: &Path) -> Result<(), ProviderError> {
        inspect_artifact(&ArtifactSource::new(path)).map_err(error)?;
        Ok(())
    }

    fn load_model(
        resolved: &ResolvedModelPaths,
        settings: &ModelSettings,
    ) -> Result<Session, ProviderError> {
        if settings.draft_model.is_some() && resolved.draft_model_path.is_none() {
            return Err(error("The selected draft model is not available locally. Download it before enabling speculative decoding."));
        }
        let factory = MlxBackendFactory::default();
        let device = device_plan(&factory)?;
        let mut plan = ExecutionPlan::fully_resident(device.clone());
        if let Some(draft) = &resolved.draft_model_path {
            plan = plan.with_drafting(DraftingPlan::External {
                residency: ResidencyPlan::FullyResident,
                model: draft.to_string_lossy().into_owned(),
                placement: DraftPlacementPlan::Device { device },
                max_draft_tokens: 4,
                lookahead: false,
                adaptive_lookahead: false,
            });
        }
        let mut source = ArtifactSource::new(&resolved.model_path);
        if let Some(projector) = &resolved.mmproj_path {
            source = source.with_projector(CompanionSelection::Explicit(projector.clone()));
        }
        let prepared = PreparedTextModel::from_artifact(
            inspect_artifact(&source).map_err(error)?,
            text_options(settings)?,
        )
        .map_err(error)?;
        let mut selected = prepared
            .select_execution_plan(&factory, &plan, Default::default())
            .map_err(error)?;
        let report = selected.inspect(TextInspectionOptions::default());
        if !report.is_loadable() {
            return Err(error(
                report
                    .issues
                    .iter()
                    .filter(|issue| issue.severity == InspectionSeverity::Error)
                    .map(|issue| issue.detail.as_str())
                    .collect::<Vec<_>>()
                    .join("; "),
            ));
        }
        selected.load().map_err(error)
    }

    struct GenerationRequest {
        system: String,
        messages: Vec<Message>,
        tools: Vec<Tool>,
        settings: ModelSettings,
        temperature: Option<f32>,
        max_tokens: Option<i32>,
        context_limit: usize,
        message_id: String,
        tx: StreamSender,
        cancellation: GenerationCancellationToken,
        reply: mpsc::SyncSender<Result<GenerationResult, ProviderError>>,
    }

    struct GenerationResult {
        input_tokens: usize,
        output_tokens: usize,
        stats: ProviderStats,
        memory_forecast: Value,
    }

    // MLX sessions own thread-local state. Only commands cross Goose's blocking-pool threads.
    pub(crate) struct InferenceModel {
        sender: Option<mpsc::Sender<GenerationRequest>>,
        worker: Option<JoinHandle<()>>,
    }

    impl Drop for InferenceModel {
        fn drop(&mut self) {
            self.sender.take();
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }

    impl InferenceModel {
        pub(crate) fn load(
            resolved: &ResolvedModelPaths,
            settings: &ModelSettings,
        ) -> Result<Self, ProviderError> {
            let resolved = resolved.clone();
            let settings = settings.clone();
            let (sender, requests) = mpsc::channel::<GenerationRequest>();
            let (ready, loaded) = mpsc::sync_channel(1);
            let worker = std::thread::Builder::new()
                .name("goose-local-inference".into())
                .spawn(move || {
                    let mut session = match load_model(&resolved, &settings) {
                        Ok(loaded) => {
                            let _ = ready.send(Ok(()));
                            loaded
                        }
                        Err(err) => {
                            let _ = ready.send(Err(err));
                            return;
                        }
                    };
                    for request in requests {
                        let result = generate(&mut session, &request);
                        let settled = session.model().synchronize().map_err(error);
                        let result = result.and_then(|output| settled.map(|()| output));
                        let _ = request.reply.send(result);
                    }
                })
                .map_err(error)?;
            let loaded_model = InferenceModel {
                sender: Some(sender),
                worker: Some(worker),
            };
            loaded.recv().map_err(error)??;
            Ok(loaded_model)
        }

        pub(crate) fn generate(
            &mut self,
            request: LocalGenerationRequest<'_>,
        ) -> Result<(), ProviderError> {
            let cancellation = GenerationCancellationToken::new();
            let monitor_token = cancellation.clone();
            let tx = request.tx.clone();
            let monitor = tokio::spawn(async move {
                tx.closed().await;
                monitor_token.cancel();
            });
            let (reply, result) = mpsc::sync_channel(1);
            let sent = self
                .sender
                .as_ref()
                .expect("live local inference worker")
                .send(GenerationRequest {
                    system: request.system.to_owned(),
                    messages: request.messages.to_vec(),
                    tools: request.tools.to_vec(),
                    settings: request.settings.clone(),
                    temperature: request.temperature,
                    max_tokens: request.max_tokens,
                    context_limit: request.context_limit,
                    message_id: request.message_id.to_owned(),
                    tx: request.tx.clone(),
                    cancellation,
                    reply,
                });
            let result = sent
                .map_err(error)
                .and_then(|()| result.recv().map_err(error))
                .and_then(|result| result);
            monitor.abort();
            let mut result = result?;
            result.stats.model_load_ms = request.model_load_ms;
            let usage = Usage::new(
                Some(result.input_tokens as i64),
                Some(result.output_tokens as i64),
                Some((result.input_tokens + result.output_tokens) as i64),
            );
            let _ = request.log.write(
                &json!({
                    "path": "mlx",
                    "stats": result.stats,
                    "memory_forecast": result.memory_forecast,
                }),
                Some(&usage),
            );
            let usage = ProviderUsage::new(request.model_name, usage).with_stats(result.stats);
            let _ = request.tx.blocking_send(Ok((None, Some(usage))));
            Ok(())
        }
    }

    pub(crate) fn available_memory_bytes() -> u64 {
        match gpu(&MlxBackendFactory::default()).map(|device| device.available_memory_bytes) {
            Ok(Observed::Available { value, .. }) => value,
            _ => 0,
        }
    }

    fn generation_settings(
        request: &GenerationRequest,
        prompt_tokens: usize,
    ) -> Result<PreparedChatGenerationSettings, ProviderError> {
        if request.context_limit > 0 && prompt_tokens >= request.context_limit {
            return Err(ProviderError::ContextLengthExceeded(format!(
                "Prompt ({prompt_tokens} tokens) exceeds context limit ({} tokens)",
                request.context_limit
            )));
        }
        let settings = &request.settings;
        let (temperature, top_k, top_p, min_p, seed, strategy) = match settings.sampling {
            SamplingConfig::Greedy => (0.0, 0, 1.0, 0.0, None, TextSamplingStrategy::Standard),
            SamplingConfig::Temperature {
                temperature,
                top_k,
                top_p,
                min_p,
                seed,
            } => (
                temperature,
                top_k,
                top_p,
                min_p,
                seed,
                TextSamplingStrategy::Standard,
            ),
            SamplingConfig::MirostatV2 { tau, eta, seed } => (
                1.0,
                0,
                1.0,
                0.0,
                seed,
                TextSamplingStrategy::MirostatV2 { tau, eta },
            ),
        };
        let temperature = request.temperature.unwrap_or(temperature);
        let headroom = if request.context_limit == 0 {
            usize::MAX
        } else {
            request.context_limit - prompt_tokens
        };
        let max_tokens = settings
            .max_output_tokens
            .or_else(|| request.max_tokens.and_then(|n| usize::try_from(n).ok()))
            .unwrap_or(if headroom == usize::MAX {
                4096
            } else {
                headroom
            })
            .min(headroom);
        Ok(PreparedChatGenerationSettings {
            overrides: GenerationConfigOverrides {
                do_sample: Some(temperature > 0.0),
                temperature: Some(temperature),
                top_k: Some(top_k),
                top_p: Some(top_p),
                min_p: Some(min_p),
                repetition_penalty: Some(settings.repeat_penalty),
                repeat_last_n: Some(settings.repeat_last_n),
                frequency_penalty: Some(settings.frequency_penalty),
                presence_penalty: Some(settings.presence_penalty),
                max_new_tokens: Some(max_tokens),
            },
            seed: u64::from(seed.unwrap_or(0)),
            strategy,
            ..Default::default()
        })
    }

    fn prepare(
        request: &GenerationRequest,
        emulated: bool,
        supports_vision: bool,
    ) -> Result<ChatInputRequest, ProviderError> {
        let messages = if emulated {
            let system = format!(
                "{}\n{}\n{}",
                request.system,
                load_tiny_model_prompt(),
                build_emulator_tool_description(
                    &request.tools,
                    request.tools.iter().any(|t| t.name == CODE_EXECUTION_TOOL)
                )
            );
            let mut values = vec![json!({"role": "system", "content": system})];
            for message in request.messages.iter().filter(|m| m.is_agent_visible()) {
                let mut text_message = message.clone();
                text_message
                    .content
                    .retain(|content| !matches!(content, MessageContent::Image(_)));
                let text = extract_text_content(&text_message);
                let mut content = vec![json!({"type": "text", "text": text})];
                for item in &message.content {
                    if let MessageContent::Image(image) = item {
                        content.push(json!({"type": "image_url", "image_url": {"url": format!("data:{};base64,{}", image.mime_type, image.data)}}));
                    }
                }
                values.push(json!({"role": if message.role == rmcp::model::Role::User { "user" } else { "assistant" }, "content": content}));
            }
            values
        } else {
            let mut values = vec![json!({"role": "system", "content": request.system})];
            values.extend(openai::format_messages_with_options(
                &request.messages,
                &ImageFormat::OpenAi,
                openai::OpenAiFormatOptions {
                    supports_vision,
                    preserve_thinking_context: true,
                    ..Default::default()
                },
            ));
            values
        };
        let messages = messages
            .into_iter()
            .map(chat_message)
            .collect::<Result<_, _>>()?;
        let tools = if emulated {
            Vec::new()
        } else {
            request
                .tools
                .iter()
                .map(|tool| ChatToolDefinition {
                    name: tool.name.to_string(),
                    description: tool.description.as_ref().map(ToString::to_string),
                    parameters: json!(tool.input_schema),
                })
                .collect()
        };
        Ok(ChatInputRequest {
            messages,
            tools,
            options: ChatPreparationOptions {
                tool_choice: if emulated || request.tools.is_empty() {
                    ToolChoice::None
                } else {
                    ToolChoice::Auto
                },
                enable_thinking: Some(request.settings.enable_thinking),
                // Goose enables thinking by default, including for plain-text models.
                allow_unparsed_reasoning: true,
                add_generation_prompt: true,
                content_format: ChatContentFormat::String {
                    separator: "\n".into(),
                },
                ..Default::default()
            },
        })
    }

    fn chat_message(message: Value) -> Result<ChatMessage, ProviderError> {
        let content = match &message["content"] {
            Value::String(text) => vec![ChatPart::Text(text.clone())],
            Value::Array(parts) => parts
                .iter()
                .map(|part| {
                    if part["type"] == "text" {
                        return Ok(ChatPart::Text(
                            part["text"].as_str().unwrap_or_default().to_owned(),
                        ));
                    }
                    let url = part["image_url"]["url"]
                        .as_str()
                        .ok_or_else(|| error("Missing image data"))?;
                    let (_, data) = url
                        .split_once(',')
                        .filter(|(prefix, _)| {
                            prefix.starts_with("data:") && prefix.ends_with(";base64")
                        })
                        .ok_or_else(|| {
                            error("Attach images directly; local inference does not fetch remote image URLs")
                        })?;
                    let bytes = BASE64_STANDARD.decode(data).map_err(error)?;
                    let image = image::load_from_memory(&bytes).map_err(error)?.into_rgb8();
                    let (width, height) = image.dimensions();
                    Ok(ChatPart::Image(
                        RgbImage::new(image.into_raw(), width, height).map_err(error)?,
                    ))
                })
                .collect::<Result<_, ProviderError>>()?,
            _ => Vec::new(),
        };
        Ok(match message["role"].as_str() {
            Some("system") => ChatMessage::System(content),
            Some("user") => ChatMessage::User(content),
            Some("assistant") => ChatMessage::Assistant {
                content,
                reasoning_content: message["reasoning_content"].as_str().map(str::to_owned),
                tool_calls: message["tool_calls"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|call| {
                        ChatToolCall::from_json_arguments(
                            call["id"].as_str().map(str::to_owned),
                            call["function"]["name"].as_str().unwrap_or_default(),
                            call["function"]["arguments"].as_str().unwrap_or_default(),
                        )
                        .map_err(error)
                    })
                    .collect::<Result<_, _>>()?,
            },
            Some("tool") => ChatMessage::Tool {
                tool_call_id: message["tool_call_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                name: message["name"].as_str().map(str::to_owned),
                content,
            },
            role => return Err(error(format!("Unsupported chat role: {role:?}"))),
        })
    }

    fn generate(
        session: &mut Session,
        request: &GenerationRequest,
    ) -> Result<GenerationResult, ProviderError> {
        if request.tx.is_closed() {
            request.cancellation.cancel();
        }
        if request.cancellation.is_cancelled() {
            return Ok(GenerationResult {
                input_tokens: 0,
                output_tokens: 0,
                stats: ProviderStats::default(),
                memory_forecast: Value::Null,
            });
        }
        session.model_mut().reset().map_err(error)?;
        let supports_vision = session
            .model_mut()
            .capabilities()
            .map_err(error)?
            .modalities
            .image;
        let mut emulated = !request.tools.is_empty()
            && request.settings.tool_calling == ToolCallingMode::ForceEmulated;
        let prepared =
            session
                .model_mut()
                .prepare_typed_chat(prepare(request, emulated, supports_vision)?);
        let prepared = match prepared {
            Ok(prepared)
                if emulated
                    || request.tools.is_empty()
                    || matches!(
                        prepared.chat().native_tool_support(),
                        NativeToolSupport::Supported
                    ) =>
            {
                prepared
            }
            Ok(_) if request.settings.tool_calling == ToolCallingMode::Auto => {
                emulated = true;
                session
                    .model_mut()
                    .prepare_typed_chat(prepare(request, true, supports_vision)?)
                    .map_err(error)?
            }
            Err(ChatInputPreparationError::Text(TextModelError::UnsupportedCapability(
                ChatCapabilityRejection::NativeTools(_),
            ))) if request.settings.tool_calling == ToolCallingMode::Auto => {
                emulated = true;
                session
                    .model_mut()
                    .prepare_typed_chat(prepare(request, true, supports_vision)?)
                    .map_err(error)?
            }
            Ok(prepared) => {
                return Err(error(format!(
                    "Native tools unavailable: {:?}",
                    prepared.chat().native_tool_support()
                )))
            }
            Err(err) => return Err(error(err)),
        };
        let started = Instant::now();
        let prepared = session
            .model()
            .materialize_chat_input(prepared)
            .map_err(error)?;
        let input_tokens = usize::try_from(prepared.count().model_positions).map_err(error)?;
        let settings = generation_settings(request, input_tokens)?;
        let (chat, payload) = prepared.into_parts();
        let output_mode = if matches!(chat.semantic_support(), SemanticSupport::Supported) {
            OutputMode::Semantic
        } else {
            OutputMode::Text
        };
        let mut emitter = Emitter::new(request, emulated);
        let generation = InferenceRequest {
            input: payload.into_input(session.model(), &chat).map_err(error)?,
            output_mode,
            settings,
            caller_stop_sequences: &[],
            cancellation: request.cancellation.clone(),
            control_handle: None,
            on_event: |event| emitter.event(event),
        };
        let memory_forecast = forecast_diagnostic(
            session.forecast_generation(&generation, &GenerationForecastOptions::default()),
        );
        let output = session.generate(generation).map_err(error)?;
        let output_tokens = output.token_ids.len();
        let timing = *output.timing();
        let draft = output.stats().drafting.as_ref().map(|stats| DraftStats {
            model: request.settings.draft_model.clone(),
            draft_tokens: stats.draft_tokens(),
            accepted_tokens: stats.accepted_tokens(),
            target_tokens: stats.target_tokens(),
            rounds: stats.rounds(),
            accept_rate: stats.accept_rate(),
        });
        emitter.finish();
        Ok(GenerationResult {
            input_tokens,
            output_tokens,
            memory_forecast,
            stats: ProviderStats {
                time_to_first_token_ms: timing.time_to_first_token().map(|d| d.as_millis() as u64),
                elapsed_ms: Some(started.elapsed().as_millis() as u64),
                output_tokens: Some(output_tokens),
                draft,
                ..Default::default()
            },
        })
    }

    fn forecast_diagnostic(forecast: Result<GenerationForecast, GenerationForecastError>) -> Value {
        match forecast {
            Ok(forecast) => json!({ "forecast": forecast }),
            Err(error) => json!({ "error": error.to_string() }),
        }
    }

    struct Emitter<'a> {
        request: &'a GenerationRequest,
        emulator: Option<StreamingEmulatorParser>,
        emulated_tool_emitted: bool,
    }

    impl<'a> Emitter<'a> {
        fn new(request: &'a GenerationRequest, emulated: bool) -> Self {
            Self {
                request,
                emulator: emulated.then(|| {
                    StreamingEmulatorParser::new(
                        request.tools.iter().any(|t| t.name == CODE_EXECUTION_TOOL),
                    )
                }),
                emulated_tool_emitted: false,
            }
        }
        fn send(&mut self, mut message: Message) {
            message.id = Some(self.request.message_id.clone());
            if self
                .request
                .tx
                .blocking_send(Ok((Some(message), None)))
                .is_err()
            {
                self.request.cancellation.cancel();
            }
        }
        fn content(&mut self, text: &str) {
            if let Some(parser) = &mut self.emulator {
                let actions = parser.process_chunk(text);
                for action in actions {
                    let (message, is_tool) =
                        message_for_emulator_action(&action, &self.request.message_id);
                    self.send(message);
                    if is_tool {
                        self.emulated_tool_emitted = true;
                        self.request.cancellation.cancel();
                        break;
                    }
                }
            } else if !text.is_empty() {
                self.send(Message::assistant().with_text(text));
            }
        }
        fn event(&mut self, event: SemanticEvent) {
            match event {
                SemanticEvent::TextDelta(text) => self.content(&text),
                SemanticEvent::ReasoningDelta(text) if self.request.settings.enable_thinking => {
                    self.send(Message::assistant().with_thinking(text, ""))
                }
                SemanticEvent::ToolCallCompleted {
                    id,
                    name,
                    arguments,
                    ..
                } => {
                    self.send(Message::assistant().with_tool_request(
                        id,
                        Ok(CallToolRequestParams::new(name).with_arguments(arguments)),
                    ));
                }
                _ => {}
            }
        }
        fn finish(&mut self) {
            if self.request.tx.is_closed() || self.emulated_tool_emitted {
                return;
            }
            if let Some(parser) = &mut self.emulator {
                let actions = parser.flush();
                for action in actions {
                    let (message, is_tool) =
                        message_for_emulator_action(&action, &self.request.message_id);
                    self.send(message);
                    if is_tool {
                        break;
                    }
                }
            }
        }
    }

    fn error(error: impl std::fmt::Display) -> ProviderError {
        ProviderError::ExecutionError(format!("oi-kit-inference: {error}"))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        type StreamReceiver = tokio::sync::mpsc::Receiver<
            Result<(Option<Message>, Option<ProviderUsage>), ProviderError>,
        >;

        fn request() -> (GenerationRequest, StreamReceiver) {
            let (tx, rx) = tokio::sync::mpsc::channel(16);
            let (reply, _) = mpsc::sync_channel(1);
            (
                GenerationRequest {
                    system: String::new(),
                    messages: Vec::new(),
                    tools: Vec::new(),
                    settings: ModelSettings::default(),
                    temperature: None,
                    max_tokens: None,
                    context_limit: 1024,
                    message_id: "turn".into(),
                    tx,
                    cancellation: GenerationCancellationToken::new(),
                    reply,
                },
                rx,
            )
        }

        #[test]
        fn native_chat_forwards_user_and_tool_images_when_vision_is_available() {
            const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC";
            let (mut request, _) = request();
            request.messages = vec![
                Message::user().with_image(PNG, "image/png"),
                Message::user().with_tool_response(
                    "capture",
                    Ok(rmcp::model::CallToolResult::success(vec![
                        rmcp::model::ContentBlock::image(PNG, "image/png"),
                    ])),
                ),
            ];
            for (supports_vision, expected_images) in [(true, 2), (false, 0)] {
                let input = prepare(&request, false, supports_vision).unwrap();
                let images = input
                    .messages
                    .iter()
                    .filter_map(|m| match m {
                        ChatMessage::User(parts) => Some(parts),
                        _ => None,
                    })
                    .flatten()
                    .filter(|part| matches!(part, ChatPart::Image(_)))
                    .count();
                assert_eq!(images, expected_images);
            }
        }

        #[test]
        fn native_calls_are_published_only_when_completed() {
            let (request, mut rx) = request();
            let mut emitter = Emitter::new(&request, false);
            emitter.event(SemanticEvent::ToolCallStart {
                index: 0,
                id: "call".into(),
                name: "extension.original".into(),
            });
            emitter.event(SemanticEvent::ToolArgumentsDelta {
                index: 0,
                json_fragment: r#"{"command":"pwd"}"#.into(),
            });
            assert!(rx.try_recv().is_err());
            emitter.event(SemanticEvent::ToolCallCompleted {
                index: 0,
                id: "call".into(),
                name: "extension.original".into(),
                arguments: serde_json::from_str(r#"{"command":"pwd"}"#).unwrap(),
            });
            let (message, _) = rx.try_recv().unwrap().unwrap();
            let message = message.unwrap();
            let MessageContent::ToolRequest(call) = &message.content[0] else {
                panic!("expected a tool request")
            };
            assert_eq!(call.tool_call.as_ref().unwrap().name, "extension.original");
            assert_eq!(
                call.tool_call.as_ref().unwrap().arguments.as_ref().unwrap()["command"],
                "pwd"
            );
            emitter.finish();
            assert!(rx.try_recv().is_err());
        }

        #[test]
        fn cancelled_partial_native_call_is_not_executable() {
            let (request, mut rx) = request();
            let mut emitter = Emitter::new(&request, false);
            emitter.event(SemanticEvent::ToolCallStart {
                index: 0,
                id: "call".into(),
                name: "shell".into(),
            });
            emitter.event(SemanticEvent::ToolArgumentsDelta {
                index: 0,
                json_fragment: "{\"command\":".into(),
            });
            request.cancellation.cancel();
            emitter.finish();
            assert!(rx.try_recv().is_err());
        }

        #[test]
        fn sampling_preserves_mirostat_penalties_and_context_headroom() {
            let (mut request, _rx) = request();
            request.settings.sampling = SamplingConfig::MirostatV2 {
                tau: 3.0,
                eta: 0.2,
                seed: Some(7),
            };
            request.settings.repeat_penalty = 1.2;
            request.settings.frequency_penalty = 0.4;
            request.settings.max_output_tokens = Some(512);
            let sampling = generation_settings(&request, 1000).unwrap();
            assert_eq!(
                sampling.strategy,
                TextSamplingStrategy::MirostatV2 { tau: 3.0, eta: 0.2 }
            );
            assert_eq!(sampling.seed, 7);
            assert_eq!(sampling.overrides.repetition_penalty, Some(1.2));
            assert_eq!(sampling.overrides.frequency_penalty, Some(0.4));
            assert_eq!(sampling.overrides.max_new_tokens, Some(24));
            assert!(matches!(
                generation_settings(&request, 1024),
                Err(ProviderError::ContextLengthExceeded(_))
            ));
        }
    }
}

#[cfg(not(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(
        any(target_os = "linux", target_os = "windows"),
        target_arch = "x86_64",
        feature = "cuda"
    )
)))]
mod imp {
    use super::*;
    use crate::backend::LocalGenerationRequest;
    use crate::model::ModelSettings;
    use crate::ResolvedModelPaths;
    use oi_kit_provider_types::errors::ProviderError;
    use std::path::Path;

    pub(crate) struct DecisionModel;
    impl DecisionModel {
        pub(crate) fn load(_: &Path) -> Result<Self, ProviderError> {
            Err(unavailable())
        }
        pub(crate) fn evaluate(
            &mut self,
            _: oi_kit_provider_types::decision::DecisionRequest,
        ) -> Result<oi_kit_provider_types::decision::DecisionResponse, ProviderError> {
            Err(unavailable())
        }
    }
    pub(crate) struct InferenceModel;

    fn unavailable() -> ProviderError {
        ProviderError::ExecutionError(
            unavailable_reason()
                .expect("unavailable local inference build")
                .into(),
        )
    }
    #[cfg(feature = "hf-hub")]
    pub(crate) fn model_type_unsupported_reason(_: Option<&str>) -> Option<String> {
        unavailable_reason().map(str::to_owned)
    }

    pub(crate) fn validate_model_directory(_path: &Path) -> Result<(), ProviderError> {
        Err(unavailable())
    }
    impl InferenceModel {
        pub(crate) fn load(
            resolved: &ResolvedModelPaths,
            _: &ModelSettings,
        ) -> Result<Self, ProviderError> {
            Err(ProviderError::ExecutionError(format!(
                "Cannot load '{}'. {}",
                resolved.model_path.display(),
                unavailable_reason().expect("unavailable local inference build")
            )))
        }
        pub(crate) fn generate(
            &mut self,
            _: LocalGenerationRequest<'_>,
        ) -> Result<(), ProviderError> {
            Err(unavailable())
        }
    }

    pub(crate) fn available_memory_bytes() -> u64 {
        0
    }
}

pub(crate) use imp::{
    available_memory_bytes, validate_model_directory, DecisionModel, InferenceModel,
};

#[cfg(feature = "hf-hub")]
pub(crate) use imp::model_type_unsupported_reason;
