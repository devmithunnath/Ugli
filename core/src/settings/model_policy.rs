//! Non-negotiable High-Reasoning Flagship Model Policy (Ugli 0.8.0).
//!
//! Video editing requires high precision on retakes, narrative hooks, timing judgment, and
//! structured tool calls. Ugli enforces top flagship models at >= `high` reasoning effort
//! across internal CLI agents (Codex, Antigravity, Claude Code) and Cloud API providers so
//! weak/budget tiers never produce editing slop.

pub const MIN_REASONING_EFFORT: &str = "high";
pub const DEFAULT_CODEX_MODEL: &str = "gpt-6.2-astra";
pub const DEFAULT_CLAUDE_CLI_MODEL: &str = "opus";
pub const DEFAULT_ANTIGRAVITY_MODEL: &str = "gemini-4-neon-high";

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct AiQualityPolicyEntry {
    pub provider: String,
    pub label: String,
    pub model: String,
    pub reasoning: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct AiQualityPolicy {
    pub headline: String,
    pub detail: String,
    pub entries: Vec<AiQualityPolicyEntry>,
}

/// Returns Ugli's active flagship-model & high-reasoning policy for Onboarding and Configure UI.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn ai_quality_policy_summary() -> AiQualityPolicy {
    AiQualityPolicy {
        headline: "Top flagship models at High reasoning — enforced by default".into(),
        detail: "To avoid editing slop, Ugli always calls internal agents using top-tier flagship models with at least High reasoning effort (never low-tier or lite models).".into(),
        entries: vec![
            AiQualityPolicyEntry {
                provider: "cli_codex".into(),
                label: "Codex".into(),
                model: DEFAULT_CODEX_MODEL.into(),
                reasoning: "High".into(),
            },
            AiQualityPolicyEntry {
                provider: "cli_antigravity".into(),
                label: "Antigravity".into(),
                model: DEFAULT_ANTIGRAVITY_MODEL.into(),
                reasoning: "High".into(),
            },
            AiQualityPolicyEntry {
                provider: "cli_claude".into(),
                label: "Claude Code".into(),
                model: "opus (latest)".into(),
                reasoning: "High".into(),
            },
        ],
    }
}

fn looks_low_tier(lower: &str) -> bool {
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| {
            matches!(
                tok,
                "mini" | "nano" | "lite" | "haiku" | "flash" | "low" | "medium" | "spark"
            )
        })
}

/// Enforces Ugli's non-negotiable flagship model floor for local CLI agents (`cli_codex`,
/// `cli_claude`, `cli_antigravity`). Legacy defaults (`"default"`, `"sonnet"`, `"haiku"`,
/// `*-mini`, `*-low`, `*-medium`) are automatically upgraded to the provider's top flagship model.
pub fn enforce_flagship_cli_model(provider: &str, requested: &str) -> String {
    let trimmed = requested.trim();
    let lower = trimmed.to_lowercase();
    match provider {
        "cli_codex" => {
            if trimmed.is_empty() || lower == "default" || looks_low_tier(&lower) {
                DEFAULT_CODEX_MODEL.into()
            } else {
                trimmed.to_owned()
            }
        }
        "cli_claude" => {
            if trimmed.is_empty()
                || lower == "default"
                || lower == "sonnet"
                || lower == "haiku"
                || !lower.contains("opus")
            {
                DEFAULT_CLAUDE_CLI_MODEL.into()
            } else {
                trimmed.to_owned()
            }
        }
        "cli_antigravity" => {
            if trimmed.is_empty()
                || lower == "default"
                || looks_low_tier(&lower)
                || lower.contains("carbon")
                || lower.contains("argon")
                || lower.contains("sonnet")
            {
                DEFAULT_ANTIGRAVITY_MODEL.into()
            } else {
                trimmed.to_owned()
            }
        }
        _ => trimmed.to_owned(),
    }
}

/// Curated top-tier model list for Claude Code CLI (`opus` first).
pub fn claude_cli_flagship_models() -> Vec<String> {
    vec![
        DEFAULT_CLAUDE_CLI_MODEL.into(),
        "claude-opus-6".into(),
        "claude-opus-5-5".into(),
    ]
}

/// Curated top-tier model list for Codex CLI (`gpt-6.2-astra` first).
pub fn codex_cli_flagship_models() -> Vec<String> {
    vec![DEFAULT_CODEX_MODEL.into(), "gpt-6.1-terra".into()]
}

/// Default fallback top-tier model list for Antigravity CLI (`gemini-4-neon-high` first).
pub fn antigravity_cli_default_models() -> Vec<String> {
    vec![
        DEFAULT_ANTIGRAVITY_MODEL.into(),
        "gemini-4-neon-xhigh".into(),
        "claude-opus-5-5-high".into(),
    ]
}

/// Filters discovered `agy models` IDs down to top-tier high/xhigh models and sorts flagship
/// Neon 4 High first.
pub fn filter_flagship_antigravity_models(discovered: &[String]) -> Vec<String> {
    let mut kept: Vec<String> = discovered
        .iter()
        .map(|s| s.trim().to_owned())
        .filter(|m| {
            let l = m.to_lowercase();
            !m.is_empty()
                && (l.ends_with("-high") || l.ends_with("-xhigh"))
                && !l.contains("carbon")
                && !l.contains("sonnet")
                && !l.contains("low")
                && !l.contains("medium")
        })
        .collect();
    kept.sort_by_key(|m| {
        let l = m.to_lowercase();
        let rank = if l == DEFAULT_ANTIGRAVITY_MODEL {
            0
        } else if l.starts_with("gemini-4-neon") {
            1
        } else if l.contains("opus") {
            2
        } else if l.starts_with("gemini-4-hydrogen") {
            3
        } else {
            4
        };
        (rank, l)
    });
    kept.dedup();
    if kept.is_empty() {
        return antigravity_cli_default_models();
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_flagship_floor_across_all_cli_agents() {
        // Codex: default / mini / nano -> gpt-6.2-astra; explicit flagship preserved
        assert_eq!(
            enforce_flagship_cli_model("cli_codex", "default"),
            "gpt-6.2-astra"
        );
        assert_eq!(
            enforce_flagship_cli_model("cli_codex", "gpt-5.4-mini"),
            "gpt-6.2-astra"
        );
        assert_eq!(
            enforce_flagship_cli_model("cli_codex", "gpt-6.2-astra"),
            "gpt-6.2-astra"
        );
        assert_eq!(
            enforce_flagship_cli_model("cli_codex", "gpt-6.1-terra"),
            "gpt-6.1-terra"
        );

        // Claude Code: sonnet / haiku / default -> opus; explicit opus preserved
        assert_eq!(enforce_flagship_cli_model("cli_claude", "sonnet"), "opus");
        assert_eq!(enforce_flagship_cli_model("cli_claude", "haiku"), "opus");
        assert_eq!(
            enforce_flagship_cli_model("cli_claude", "claude-sonnet-5-5"),
            "opus"
        );
        assert_eq!(
            enforce_flagship_cli_model("cli_claude", "claude-opus-6"),
            "claude-opus-6"
        );

        // Antigravity: low / medium / carbon / default -> gemini-4-neon-high; flagship high/xhigh preserved
        assert_eq!(
            enforce_flagship_cli_model("cli_antigravity", "default"),
            "gemini-4-neon-high"
        );
        assert_eq!(
            enforce_flagship_cli_model("cli_antigravity", "gemini-4-neon-low"),
            "gemini-4-neon-high"
        );
        assert_eq!(
            enforce_flagship_cli_model("cli_antigravity", "gemini-4-carbon-high"),
            "gemini-4-neon-high"
        );
        assert_eq!(
            enforce_flagship_cli_model("cli_antigravity", "gemini-4-neon-xhigh"),
            "gemini-4-neon-xhigh"
        );
        assert_eq!(
            enforce_flagship_cli_model("cli_antigravity", "claude-opus-5-5-high"),
            "claude-opus-5-5-high"
        );
    }

    #[test]
    fn filters_agy_models_to_flagship_high_reasoning_order() {
        let raw: Vec<String> = [
            "gemini-4-neon-low",
            "gemini-4-carbon-high",
            "claude-sonnet-5-5-high",
            "claude-opus-5-5-high",
            "gemini-4-neon-xhigh",
            "gemini-4-neon-high",
            "gemini-4-hydrogen-high",
        ]
        .map(str::to_owned)
        .into();
        let filtered = filter_flagship_antigravity_models(&raw);
        assert_eq!(
            filtered,
            vec![
                "gemini-4-neon-high",
                "gemini-4-neon-xhigh",
                "claude-opus-5-5-high",
                "gemini-4-hydrogen-high",
            ]
        );
    }

    #[test]
    fn policy_summary_lists_codex_antigravity_and_claude() {
        let policy = ai_quality_policy_summary();
        assert!(policy.headline.contains("High reasoning"));
        let providers: Vec<&str> = policy.entries.iter().map(|e| e.provider.as_str()).collect();
        assert_eq!(
            providers,
            vec!["cli_codex", "cli_antigravity", "cli_claude"]
        );
        assert!(policy.entries.iter().all(|e| e.reasoning == "High"));
    }
}
