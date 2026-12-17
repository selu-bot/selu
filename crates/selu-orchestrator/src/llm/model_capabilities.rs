/// Model-specific request capabilities that differ across provider generations.
///
/// Sampling fields are optional in every provider payload Selu builds. Newer
/// reasoning models increasingly require provider-managed sampling and reject
/// a caller-supplied temperature, even when older models on the same API accept
/// it. Keep those compatibility rules in one place so direct and Bedrock-backed
/// models behave consistently.
pub fn supports_configurable_temperature(provider_id: &str, model_id: &str) -> bool {
    let provider = provider_id.to_ascii_lowercase();
    let model = model_id.to_ascii_lowercase();

    match provider.as_str() {
        "openai" => !openai_uses_managed_temperature(&model),
        "anthropic" => !anthropic_uses_managed_temperature(&model),
        "bedrock" => {
            !openai_uses_managed_temperature(&model) && !anthropic_uses_managed_temperature(&model)
        }
        _ => true,
    }
}

fn openai_uses_managed_temperature(model: &str) -> bool {
    model.starts_with("gpt-5")
        || model.contains(".gpt-5")
        || ["o1", "o3", "o4"].iter().any(|family| {
            model == *family
                || model.starts_with(&format!("{family}-"))
                || model.contains(&format!(".{family}-"))
        })
}

fn anthropic_uses_managed_temperature(model: &str) -> bool {
    let is_claude_5 =
        model.contains("claude-") && model.split(['-', '.']).any(|segment| segment == "5");

    is_claude_5
        || [
            "claude-fable-",
            "claude-mythos-",
            "claude-opus-4-7",
            "claude-opus-4-8",
        ]
        .iter()
        .any(|family| model.contains(family))
}

/// How a provider is told how hard to think, for the models that can be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReasoningControl {
    /// Anthropic's models, direct or through Bedrock: adaptive thinking
    /// (`thinking: {type: "adaptive"}`) with `output_config.effort`.
    AdaptiveThinking,
    /// OpenAI's reasoning models: `reasoning_effort` on Chat Completions.
    ReasoningEffort,
}

/// Whether, and how, a model can be told how hard to think. `None` for every
/// model that is not known to accept it: an unknown parameter is an error
/// with these APIs, so nothing is sent on a guess.
pub fn reasoning_control(provider_id: &str, model_id: &str) -> Option<ReasoningControl> {
    let provider = provider_id.to_ascii_lowercase();
    let model = model_id.to_ascii_lowercase();
    match provider.as_str() {
        "anthropic" | "bedrock" if anthropic_has_adaptive_thinking(&model) => {
            Some(ReasoningControl::AdaptiveThinking)
        }
        "openai" if openai_uses_managed_temperature(&model) => {
            Some(ReasoningControl::ReasoningEffort)
        }
        _ => None,
    }
}

/// Adaptive thinking with an effort level exists from Claude Opus 4.6 and
/// Sonnet 4.6 on, and on every model of generation 5 and of the Fable and
/// Mythos lines. Earlier models (Haiku 4.5, Sonnet 4.5, …) reject it.
fn anthropic_has_adaptive_thinking(model: &str) -> bool {
    if !model.contains("claude-") {
        return false;
    }
    let segments: Vec<&str> = model.split(['-', '.', ':']).collect();
    let Some(family_at) = segments
        .iter()
        .position(|segment| matches!(*segment, "opus" | "sonnet" | "haiku" | "fable" | "mythos"))
    else {
        return false;
    };
    let family = segments[family_at];
    if matches!(family, "fable" | "mythos") {
        return true;
    }
    // A version number is one or two digits; eight digits are a date.
    let number = |at: usize| {
        segments
            .get(at)
            .filter(|segment| segment.len() <= 2)
            .and_then(|segment| segment.parse::<u32>().ok())
    };
    let Some(major) = number(family_at + 1) else {
        return false;
    };
    let minor = number(family_at + 2).unwrap_or(0);
    major >= 5 || (major == 4 && minor >= 6 && family != "haiku")
}

#[cfg(test)]
mod tests {
    use super::{ReasoningControl, reasoning_control, supports_configurable_temperature};

    #[test]
    fn only_models_known_to_take_it_are_told_how_hard_to_think() {
        let adaptive = Some(ReasoningControl::AdaptiveThinking);
        for model in [
            "claude-haiku-5-5",
            "claude-sonnet-5",
            "claude-opus-5-5",
            "claude-fable-5-2",
            "claude-mythos-preview",
            "claude-opus-4-8",
            "claude-opus-4-6",
            "claude-sonnet-4-6",
        ] {
            assert_eq!(reasoning_control("anthropic", model), adaptive, "{model}");
        }
        for model in [
            "global.anthropic.claude-haiku-5-5",
            "us.anthropic.claude-opus-4-6-v1",
            "anthropic.claude-sonnet-4-6",
        ] {
            assert_eq!(reasoning_control("bedrock", model), adaptive, "{model}");
        }
        for model in [
            "claude-haiku-4-5",
            "claude-haiku-4-5-20251001",
            "claude-sonnet-4-5",
            "claude-opus-4-5-20251101",
            "claude-sonnet-4-20250514",
            "claude-3-5-sonnet-20241022",
        ] {
            assert_eq!(reasoning_control("anthropic", model), None, "{model}");
        }
        assert_eq!(
            reasoning_control("bedrock", "us.anthropic.claude-sonnet-4-20250514-v1:0"),
            None
        );
        // Someone else's model behind Bedrock: not known, so not told.
        assert_eq!(reasoning_control("bedrock", "us.openai.gpt-5.6-sol"), None);
        assert_eq!(reasoning_control("bedrock", "amazon.nova-pro-v1:0"), None);

        assert_eq!(
            reasoning_control("openai", "gpt-5.6"),
            Some(ReasoningControl::ReasoningEffort)
        );
        assert_eq!(
            reasoning_control("openai", "o4-mini"),
            Some(ReasoningControl::ReasoningEffort)
        );
        assert_eq!(reasoning_control("openai", "gpt-4o"), None);
        // Servers that only speak the same protocol are left alone.
        assert_eq!(reasoning_control("grok", "grok-4"), None);
        assert_eq!(reasoning_control("local", "gpt-5-local"), None);
    }

    #[test]
    fn openai_reasoning_models_use_managed_temperature() {
        assert!(!supports_configurable_temperature("openai", "gpt-5.6"));
        assert!(!supports_configurable_temperature("openai", "o4-mini"));
        assert!(supports_configurable_temperature("openai", "gpt-4o"));
    }

    #[test]
    fn modern_anthropic_models_use_managed_temperature() {
        assert!(!supports_configurable_temperature(
            "anthropic",
            "claude-fable-5-1"
        ));
        assert!(!supports_configurable_temperature(
            "anthropic",
            "claude-opus-4-8"
        ));
        assert!(supports_configurable_temperature(
            "anthropic",
            "claude-sonnet-4-20250514"
        ));
    }

    #[test]
    fn bedrock_inference_profile_prefixes_are_supported() {
        assert!(!supports_configurable_temperature(
            "bedrock",
            "global.anthropic.claude-fable-5-1"
        ));
        assert!(!supports_configurable_temperature(
            "bedrock",
            "us.openai.gpt-5.6-sol"
        ));
        assert!(supports_configurable_temperature(
            "bedrock",
            "us.anthropic.claude-sonnet-4-20250514-v1:0"
        ));
    }
}
