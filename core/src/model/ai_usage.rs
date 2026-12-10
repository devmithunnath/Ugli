//! Batch T5: Persistent Per-Project Cumulative AI Token & Cost Ledger.
//!
//! Tracks exact in-app AI token usage (`accuracy: "measured"`) and honest MCP traffic
//! estimates (`accuracy: "estimated"`, upgradable to `"measured"` via optional `_usage`
//! metadata with zero double-counting), plus 0-token local Rust engine ops.
//! Never erased by timeline `Cmd+Z` undo or version switches.
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;

pub const MAX_RETAINED_USAGE_ENTRIES: usize = 250;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiUsageSource {
    InAppAi,
    McpMeasured,
    McpEstimated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiUsageAccuracy {
    Measured,
    Estimated,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelPricingRate {
    pub id: String,
    pub label: String,
    pub input_per_million_usd: f64,
    pub cached_input_per_million_usd: f64,
    pub output_per_million_usd: f64,
}

pub fn builtin_model_pricing() -> Vec<ModelPricingRate> {
    vec![
        ModelPricingRate {
            id: "standard_flagship".into(),
            label: "Standard Flagship Est.".into(),
            input_per_million_usd: 3.00,
            cached_input_per_million_usd: 0.30,
            output_per_million_usd: 15.00,
        },
        ModelPricingRate {
            id: "claude-sonnet-4".into(),
            label: "Claude Sonnet".into(),
            input_per_million_usd: 3.00,
            cached_input_per_million_usd: 0.30,
            output_per_million_usd: 15.00,
        },
        ModelPricingRate {
            id: "claude-opus-4".into(),
            label: "Claude Opus".into(),
            input_per_million_usd: 15.00,
            cached_input_per_million_usd: 1.50,
            output_per_million_usd: 75.00,
        },
        ModelPricingRate {
            id: "claude-haiku-3.5".into(),
            label: "Claude Haiku".into(),
            input_per_million_usd: 0.80,
            cached_input_per_million_usd: 0.08,
            output_per_million_usd: 4.00,
        },
        ModelPricingRate {
            id: "gemini-2.5-pro".into(),
            label: "Gemini 2.5 Pro".into(),
            input_per_million_usd: 1.25,
            cached_input_per_million_usd: 0.3125,
            output_per_million_usd: 10.00,
        },
        ModelPricingRate {
            id: "gemini-2.5-flash".into(),
            label: "Gemini 2.5 Flash".into(),
            input_per_million_usd: 0.30,
            cached_input_per_million_usd: 0.075,
            output_per_million_usd: 2.50,
        },
        ModelPricingRate {
            id: "gpt-5".into(),
            label: "GPT-5 / Codex".into(),
            input_per_million_usd: 2.50,
            cached_input_per_million_usd: 0.25,
            output_per_million_usd: 10.00,
        },
        ModelPricingRate {
            id: "gpt-4.1-mini".into(),
            label: "GPT-4.1 Mini".into(),
            input_per_million_usd: 0.40,
            cached_input_per_million_usd: 0.10,
            output_per_million_usd: 1.60,
        },
    ]
}

pub fn lookup_pricing_rate(model: Option<&str>) -> ModelPricingRate {
    let rates = builtin_model_pricing();
    if let Some(raw) = model.map(str::trim).filter(|s| !s.is_empty()) {
        let low = raw.to_ascii_lowercase();
        if let Some(exact) = rates.iter().find(|r| r.id == low) {
            return exact.clone();
        }
        if low.contains("opus") {
            return rates.into_iter().find(|r| r.id == "claude-opus-4").unwrap();
        }
        if low.contains("sonnet") {
            return rates
                .into_iter()
                .find(|r| r.id == "claude-sonnet-4")
                .unwrap();
        }
        if low.contains("haiku") {
            return rates
                .into_iter()
                .find(|r| r.id == "claude-haiku-3.5")
                .unwrap();
        }
        if low.contains("gemini") && low.contains("flash") {
            return rates
                .into_iter()
                .find(|r| r.id == "gemini-2.5-flash")
                .unwrap();
        }
        if low.contains("gemini") {
            return rates
                .into_iter()
                .find(|r| r.id == "gemini-2.5-pro")
                .unwrap();
        }
        if low.contains("mini") || low.contains("nano") {
            return rates.into_iter().find(|r| r.id == "gpt-4.1-mini").unwrap();
        }
        if low.contains("gpt") || low.contains("codex") || low.contains("o3") || low.contains("o4")
        {
            return rates.into_iter().find(|r| r.id == "gpt-5").unwrap();
        }
    }
    rates.into_iter().next().unwrap()
}

pub fn compute_cost_usd(
    input_tokens: u64,
    cached_input_tokens: u64,
    output_tokens: u64,
    rate: &ModelPricingRate,
) -> f64 {
    let uncached = input_tokens.saturating_sub(cached_input_tokens);
    let cost = (uncached as f64 / 1_000_000.0) * rate.input_per_million_usd
        + (cached_input_tokens as f64 / 1_000_000.0) * rate.cached_input_per_million_usd
        + (output_tokens as f64 / 1_000_000.0) * rate.output_per_million_usd;
    (cost * 1_000_000.0).round() / 1_000_000.0
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiUsageEntry {
    pub id: String,
    pub timestamp: String,
    pub source: AiUsageSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub operation: String,
    pub input_tokens: u64,
    #[serde(default)]
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub accuracy: AiUsageAccuracy,
    #[serde(default)]
    pub local_zero_token_ops: u32,
    #[serde(default)]
    pub estimated_cost_usd: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectAiUsageLedger {
    #[serde(default)]
    pub total_input_tokens: u64,
    #[serde(default)]
    pub total_cached_input_tokens: u64,
    #[serde(default)]
    pub total_output_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default)]
    pub total_calls: u64,
    #[serde(default)]
    pub total_local_zero_token_ops: u64,
    #[serde(default)]
    pub estimated_cost_usd: f64,
    #[serde(default)]
    pub has_estimated_entries: bool,
    #[serde(default)]
    pub has_measured_entries: bool,
    #[serde(default)]
    pub entries: Vec<AiUsageEntry>,
}

impl ProjectAiUsageLedger {
    #[allow(clippy::too_many_arguments)] // Preserve the existing public SDK signature.
    pub fn record(
        &mut self,
        source: AiUsageSource,
        client: Option<String>,
        model: Option<String>,
        operation: impl Into<String>,
        input_tokens: u64,
        cached_input_tokens: u64,
        output_tokens: u64,
        accuracy: AiUsageAccuracy,
        local_zero_token_ops: u32,
    ) -> AiUsageEntry {
        let clamped_cached = cached_input_tokens.min(input_tokens);
        let rate = lookup_pricing_rate(model.as_deref());
        let cost = compute_cost_usd(input_tokens, clamped_cached, output_tokens, &rate);
        let entry = AiUsageEntry {
            id: format!("usage-{}", Uuid::now_v7()),
            timestamp: chrono::Utc::now().to_rfc3339(),
            source,
            client,
            model,
            operation: operation.into(),
            input_tokens,
            cached_input_tokens: clamped_cached,
            output_tokens,
            accuracy,
            local_zero_token_ops,
            estimated_cost_usd: cost,
        };
        self.total_input_tokens = self.total_input_tokens.saturating_add(input_tokens);
        self.total_cached_input_tokens = self
            .total_cached_input_tokens
            .saturating_add(clamped_cached);
        self.total_output_tokens = self.total_output_tokens.saturating_add(output_tokens);
        self.total_tokens = self
            .total_input_tokens
            .saturating_add(self.total_output_tokens);
        self.total_calls = self.total_calls.saturating_add(1);
        self.total_local_zero_token_ops = self
            .total_local_zero_token_ops
            .saturating_add(u64::from(local_zero_token_ops));
        self.estimated_cost_usd =
            ((self.estimated_cost_usd + cost) * 1_000_000.0).round() / 1_000_000.0;
        match accuracy {
            AiUsageAccuracy::Measured => self.has_measured_entries = true,
            AiUsageAccuracy::Estimated => self.has_estimated_entries = true,
        }
        self.entries.push(entry.clone());
        if self.entries.len() > MAX_RETAINED_USAGE_ENTRIES {
            let excess = self.entries.len() - MAX_RETAINED_USAGE_ENTRIES;
            self.entries.drain(..excess);
        }
        entry
    }

    pub fn accuracy_label(&self) -> &'static str {
        match (self.has_measured_entries, self.has_estimated_entries) {
            (true, false) => "measured",
            (false, true) => "estimated",
            (true, true) => "mixed",
            (false, false) => "none",
        }
    }

    pub fn estimate_cost_for_model(&self, model: &str) -> f64 {
        let rate = lookup_pricing_rate(Some(model));
        compute_cost_usd(
            self.total_input_tokens,
            self.total_cached_input_tokens,
            self.total_output_tokens,
            &rate,
        )
    }

    pub fn compact_summary(&self) -> Option<Value> {
        if self.total_tokens == 0 && self.total_local_zero_token_ops == 0 {
            return None;
        }
        let mut m = Map::new();
        m.insert("inTok".into(), json!(self.total_input_tokens));
        if self.total_cached_input_tokens > 0 {
            m.insert("cachedInTok".into(), json!(self.total_cached_input_tokens));
        }
        m.insert("outTok".into(), json!(self.total_output_tokens));
        m.insert(
            "estUsd".into(),
            json!((self.estimated_cost_usd * 10_000.0).round() / 10_000.0),
        );
        m.insert("calls".into(), json!(self.total_calls));
        if self.total_local_zero_token_ops > 0 {
            m.insert("localOps".into(), json!(self.total_local_zero_token_ops));
        }
        m.insert("accuracy".into(), json!(self.accuracy_label()));
        Some(Value::Object(m))
    }
}

/// Count how many 0-token local Rust engine operations a tool executes.
pub fn local_zero_token_ops_for_tool(tool_name: &str, args: &Value) -> u32 {
    match tool_name {
        "run_qa_and_physics" => {
            if args["runPhysics"].as_bool().unwrap_or(false) {
                4
            } else {
                3
            }
        }
        "apply_project_edits" => args["operations"]
            .as_array()
            .map(|a| a.len().min(50) as u32)
            .unwrap_or(1),
        "run_dsp_physics_pass"
        | "run_post_stop_recipe"
        | "verify_cut_seams"
        | "verify_visual_composition"
        | "verify_audio_mix"
        | "verify_export_file"
        | "get_subject_framing"
        | "auto_reframe_clips"
        | "get_speech_energy"
        | "get_audio_beats"
        | "get_silences"
        | "get_audio_levels"
        | "render_quick_preview"
        | "find_best_cover_frame"
        | "export_cover_frame"
        | "get_storyboard"
        | "get_clip_frame"
        | "get_clip_preview"
        | "get_editing_brief"
        | "inspect_visuals"
        | "generate_auto_zooms"
        | "generate_auto_layouts"
        | "plan_video_template"
        | "render_template_preview" => 1,
        _ => 0,
    }
}
