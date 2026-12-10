//! Mouse, click, and window telemetry perception tool (`get_mouse_events`).
use super::{ToolContext, ToolError, ToolOutcome, ToolResult, ToolSpec};
use crate::{
    cutlist::mapping::TimelineMap,
    model::{SourceId, source::Source},
    project::Document,
    recording::telemetry::{MouseEventKind, load_source_telemetry},
    time::{FLICKS_PER_SECOND, Time},
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

pub fn spec() -> ToolSpec {
    ToolSpec {
        name: "get_mouse_events".into(),
        description: "Inspect synchronized cursor positions, clicks, drags, scrolls, and click clusters on the edited or source clock.".into(),
        read_only: true,
        destructive: false,
        input_schema: json!({
            "type": "object",
            "properties": {
                "sourceId": {"type": "string"},
                "clock": {"type": "string", "enum": ["edited", "source"]},
                "startMs": {"type": "number", "minimum": 0},
                "endMs": {"type": "number", "minimum": 0},
                "clicksOnly": {"type": "boolean", "description": "Filter to click/drag-start events only (default: false)."},
                "includeCut": {"type": "boolean", "description": "Include events inside cut-out footage (default: false on edited clock, true on source clock)."},
                "includeClusters": {"type": "boolean", "description": "Include deterministic click-cluster summaries (default: true)."},
                "offset": {"type": "integer", "minimum": 0},
                "limit": {"type": "integer", "minimum": 1, "maximum": 500}
            },
            "additionalProperties": false
        }),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Args {
    source_id: Option<String>,
    clock: Option<String>,
    start_ms: Option<f64>,
    end_ms: Option<f64>,
    clicks_only: Option<bool>,
    include_cut: Option<bool>,
    include_clusters: Option<bool>,
    offset: Option<usize>,
    limit: Option<usize>,
}

fn flicks_to_ms(flicks: i64) -> f64 {
    (flicks as f64 * 1000.0 / FLICKS_PER_SECOND as f64 * 100.0).round() / 100.0
}

fn parse_source<'a>(doc: &'a Document, raw: &str) -> ToolResult<&'a Source> {
    let uuid = Uuid::parse_str(raw.trim())
        .map_err(|_| ToolError::invalid(format!("Invalid sourceId `{raw}`.")))?;
    let id = SourceId::try_from(uuid)
        .map_err(|_| ToolError::invalid(format!("Invalid sourceId `{raw}`.")))?;
    doc.project
        .sources()
        .iter()
        .find(|s| s.id == id)
        .ok_or_else(|| ToolError::not_found(format!("Unknown sourceId `{raw}`.")))
}

pub fn execute(
    doc: &Document,
    current_revision: u64,
    raw_args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let args: Args = serde_json::from_value(raw_args.clone())
        .map_err(|e| ToolError::invalid(format!("Invalid get_mouse_events arguments: {e}")))?;

    let clock = args.clock.as_deref().unwrap_or("edited");
    if !matches!(clock, "edited" | "source") {
        return Err(ToolError::invalid("clock must be `edited` or `source`."));
    }
    let start_ms = args.start_ms.unwrap_or(0.0);
    let end_ms = args.end_ms.unwrap_or(f64::MAX);
    if !start_ms.is_finite() || start_ms < 0.0 || !end_ms.is_finite() || end_ms <= start_ms {
        return Err(ToolError::invalid("Invalid startMs/endMs range."));
    }
    let clicks_only = args.clicks_only.unwrap_or(false);
    let include_cut = args.include_cut.unwrap_or(clock == "source");
    let include_clusters = args.include_clusters.unwrap_or(true);
    let offset = args.offset.unwrap_or(0);
    let limit = args.limit.unwrap_or(200).clamp(1, 500);

    let filter_source = match args.source_id.as_deref() {
        Some(raw) => Some(parse_source(doc, raw)?),
        None => None,
    };
    let sources: Vec<&Source> = doc
        .project
        .sources()
        .iter()
        .filter(|s| filter_source.is_none_or(|f| f.id == s.id))
        .collect();
    if sources.is_empty() {
        return Err(ToolError::not_found("Project has no matching sources."));
    }

    let timeline = TimelineMap::for_project(&doc.project, &doc.cuts)
        .map_err(|e| ToolError::internal(format!("Could not map timeline clocks: {e}")))?;

    let mut telemetry_sources = 0usize;
    let mut events_all: Vec<Value> = Vec::new();
    let mut clusters_out: Vec<Value> = Vec::new();

    for source in sources {
        let Some(track) = load_source_telemetry(doc.project.id, source, ctx.cache_root) else {
            continue;
        };
        telemetry_sources += 1;
        let sid_str = source.id.as_uuid().to_string();

        if include_clusters {
            for c in track.click_clusters(FLICKS_PER_SECOND * 3, 0.16) {
                let c_start = Time(c.start_flicks);
                let c_end = Time(c.end_flicks);
                let cut = doc.cuts.excluded_sources().contains(&source.id)
                    || doc.cuts.for_source(source.id).iter().any(|k| {
                        k.removes_footage() && k.range.start() <= c_start && k.range.end() >= c_end
                    });
                if !include_cut && cut {
                    continue;
                }
                let e_start = if cut {
                    None
                } else {
                    timeline
                        .to_edited(source.id, c_start)
                        .ok()
                        .map(|t| flicks_to_ms(t.0))
                };
                let e_end = if cut {
                    None
                } else {
                    timeline
                        .to_edited(source.id, c_end)
                        .ok()
                        .map(|t| flicks_to_ms(t.0))
                };
                clusters_out.push(json!({
                    "sourceId": sid_str,
                    "sourceStartMs": flicks_to_ms(c.start_flicks),
                    "sourceEndMs": flicks_to_ms(c.end_flicks),
                    "editedStartMs": e_start,
                    "editedEndMs": e_end,
                    "centerX": (f64::from(c.center_x) * 1000.0).round() / 1000.0,
                    "centerY": (f64::from(c.center_y) * 1000.0).round() / 1000.0,
                    "clickCount": c.click_count,
                    "cut": cut,
                }));
            }
        }

        for ev in &track.events {
            if clicks_only && !ev.kind.is_click() {
                continue;
            }
            let t = Time(ev.time_flicks);
            let cut = doc.cuts.excluded_sources().contains(&source.id)
                || doc
                    .cuts
                    .for_source(source.id)
                    .iter()
                    .any(|c| c.removes_footage() && t >= c.range.start() && t < c.range.end());
            if !include_cut && cut {
                continue;
            }
            let s_ms = flicks_to_ms(ev.time_flicks);
            let e_ms = if cut {
                None
            } else {
                timeline
                    .to_edited(source.id, t)
                    .ok()
                    .map(|et| flicks_to_ms(et.0))
            };
            let check_ms = if clock == "source" {
                s_ms
            } else {
                e_ms.unwrap_or_else(|| {
                    timeline
                        .to_edited(source.id, t)
                        .ok()
                        .map(|et| flicks_to_ms(et.0))
                        .unwrap_or(0.0)
                })
            };
            if check_ms < start_ms || check_ms > end_ms {
                continue;
            }
            let _kind_check: MouseEventKind = ev.kind;
            events_all.push(json!({
                "sourceId": sid_str,
                "sourceTimeMs": s_ms,
                "editedTimeMs": e_ms,
                "kind": ev.kind,
                "x": (f64::from(ev.x) * 1000.0).round() / 1000.0,
                "y": (f64::from(ev.y) * 1000.0).round() / 1000.0,
                "cursorStyle": ev.cursor_style,
                "appName": ev.app_name,
                "windowTitle": ev.window_title,
                "cut": cut,
            }));
        }
    }

    let total = events_all.len();
    let page: Vec<Value> = events_all.into_iter().skip(offset).take(limit).collect();

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "clock": clock,
            "telemetrySources": telemetry_sources,
            "total": total,
            "offset": offset,
            "events": page,
            "clusters": clusters_out,
        }),
        mutated: false,
        undo_label: String::new(),
    })
}
