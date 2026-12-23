use oi_kit_inference::api::decision as native;
use oi_kit_provider_types::decision::{
    DecisionAnswer, DecisionQuestion, DecisionRequest, DecisionResponse, DecisionUsage,
};
use oi_kit_provider_types::errors::ProviderError;
use serde_json::Value;

pub(crate) fn input(request: DecisionRequest) -> native::DecisionRequest {
    let mut questions = Vec::with_capacity(request.questions.len());
    for (id, question) in request.questions {
        let question = match question {
            DecisionQuestion::Noul {
                instructions,
                criteria,
            } => native::DecisionQuestion::YesNo {
                instructions,
                criteria: criteria.map(|c| [c.true_description, c.false_description]),
            },
            DecisionQuestion::Choice {
                instructions,
                criteria,
            } => {
                let mut options = criteria
                    .into_iter()
                    .map(|(label, description)| native::ChoiceOption {
                        label,
                        description: Some(description),
                    })
                    .collect::<Vec<_>>();
                options.sort_by(|a, b| a.label.cmp(&b.label));
                native::DecisionQuestion::SingleChoice(native::ChoiceQuestion {
                    instructions,
                    options,
                })
            }
            DecisionQuestion::Score {
                instructions,
                criteria,
            } => native::DecisionQuestion::Score {
                instructions,
                levels: criteria,
            },
        };
        questions.push(native::DecisionItem {
            id,
            question,
            spoken: None,
        });
    }
    questions.sort_by(|a, b| a.id.cmp(&b.id));
    let state = match request.state {
        Value::String(text) => Some(text),
        Value::Null => None,
        json => Some(json.to_string()),
    };
    native::DecisionRequest {
        state,
        questions,
        ..Default::default()
    }
}

pub(crate) fn response(
    model: String,
    result: native::DecisionResponse,
) -> Result<DecisionResponse, ProviderError> {
    let mut answers = std::collections::HashMap::new();
    for result in result.answers {
        let answer = match result.answer {
            native::DecisionAnswer::YesNo { probability_yes } => DecisionAnswer::Noul {
                noul: probability_yes,
            },
            native::DecisionAnswer::SingleChoice(choice) => {
                let best = choice
                    .options
                    .iter()
                    .max_by(|a, b| a.probability.total_cmp(&b.probability))
                    .ok_or_else(|| {
                        ProviderError::ExecutionError("Decision model returned no choices".into())
                    })?;
                DecisionAnswer::Choice {
                    choice: best.label.clone(),
                    confidence: best.probability,
                    probabilities: choice
                        .options
                        .into_iter()
                        .map(|p| (p.label, p.probability))
                        .collect(),
                }
            }
            native::DecisionAnswer::Score {
                level,
                confidence,
                levels,
            } => DecisionAnswer::Score {
                score: level as f64,
                confidence,
                legend: levels
                    .iter()
                    .enumerate()
                    .map(|(i, d)| (i.to_string(), Value::String(d.label.clone())))
                    .collect(),
                probabilities: levels
                    .into_iter()
                    .enumerate()
                    .map(|(i, p)| (i.to_string(), p.probability))
                    .collect(),
            },
            _ => {
                return Err(ProviderError::ExecutionError(
                    "Unexpected local decision answer type".into(),
                ))
            }
        };
        answers.insert(result.id, answer);
    }
    Ok(DecisionResponse {
        model,
        answers,
        usage: DecisionUsage {
            input_tokens: Some(result.input_tokens as u64),
            output_tokens: Some(result.generated_tokens as u64),
            cost: None,
        },
        provider: Some(crate::local_inference::PROVIDER_NAME.into()),
        id: None,
    })
}
