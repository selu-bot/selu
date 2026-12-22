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

/// Whether a model can look at pictures it is given.
///
/// Used before a picture from a skill's tool result is passed on: a model
/// that cannot see would answer with an error, or guess. Only models known
/// to see say yes; an unknown one gets the text a skill sent with the
/// picture instead, and the person can switch pictures on by hand.
pub fn can_see(provider_id: &str, model_id: &str) -> bool {
    let provider = provider_id.to_ascii_lowercase();
    let model = model_id.to_ascii_lowercase();
    let has = |names: &[&str]| names.iter().any(|name| model.contains(name));

    match provider.as_str() {
        "anthropic" => claude_sees(&model),
        "openai" => openai_sees(&model),
        "bedrock" => {
            if model.contains("claude") {
                claude_sees(&model)
            } else if model.contains("nova") {
                has(&["nova-lite", "nova-pro", "nova-premier", "nova-2"])
            } else if model.contains("llama") {
                has(&["vision", "llama4"])
            } else {
                openai_sees(&model) || has(&["pixtral"])
            }
        }
        "grok" | "xai" => has(&["vision", "grok-4", "grok-5"]),
        // A model on the person's own machine: only the families that are
        // built to see.
        _ => has(&[
            "vision",
            "llava",
            "bakllava",
            "moondream",
            "minicpm-v",
            "pixtral",
            "gemma3",
            "gemma-3",
            "qwen2.5vl",
            "qwen2-vl",
            "qwen2.5-vl",
            "qwen3-vl",
            "-vl",
            "internvl",
        ]),
    }
}

/// Every Claude since Claude 3 sees; the two generations before do not.
fn claude_sees(model: &str) -> bool {
    model.contains("claude")
        && !["claude-2", "claude-v2", "claude-instant"]
            .iter()
            .any(|old| model.contains(old))
}

fn openai_sees(model: &str) -> bool {
    let family = |name: &str| {
        model == name
            || model.starts_with(&format!("{name}-"))
            || model.contains(&format!(".{name}"))
    };
    if model.contains("audio") || model.contains("realtime") || model.contains("tts") {
        return false;
    }
    model.contains("gpt-4o")
        || model.contains("gpt-4.1")
        || model.contains("gpt-4.5")
        || model.contains("gpt-4-turbo")
        || model.contains("gpt-5")
        || model.contains("gpt-6")
        || ((family("o1") || family("o3") || family("o4"))
            && !model.contains("o1-mini")
            && !model.contains("o1-preview")
            && !model.contains("o3-mini"))
}

#[cfg(test)]
mod seeing_tests {
    use super::can_see;

    #[test]
    fn models_known_to_see_say_yes_and_the_rest_say_no() {
        for (provider, model) in [
            ("anthropic", "claude-sonnet-5-5"),
            ("anthropic", "claude-3-haiku-20240307"),
            ("bedrock", "global.anthropic.claude-sonnet-5-5"),
            ("bedrock", "eu.amazon.nova-pro-v1:0"),
            ("openai", "gpt-4o-mini"),
            ("openai", "gpt-5.1"),
            ("openai", "o3"),
            ("grok", "grok-4"),
            ("local", "llava:13b"),
            ("local", "gemma3:12b"),
            ("local", "qwen2.5vl:7b"),
        ] {
            assert!(can_see(provider, model), "{provider} {model} sees");
        }
        for (provider, model) in [
            ("anthropic", "claude-2.1"),
            ("bedrock", "anthropic.claude-instant-v1"),
            ("bedrock", "amazon.nova-micro-v1:0"),
            ("bedrock", "meta.llama3-70b-instruct-v1:0"),
            ("openai", "gpt-3.5-turbo"),
            ("openai", "o3-mini"),
            ("openai", "gpt-4o-audio-preview"),
            ("grok", "grok-3-mini"),
            ("local", "llama3.2:3b"),
            ("local", "qwen3:8b"),
            ("local", ""),
        ] {
            assert!(!can_see(provider, model), "{provider} {model} does not see");
        }
    }
}
