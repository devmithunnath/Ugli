use crate::{
    captions::{
        self,
        edit::{self, Operation},
        jobs::{self, Job},
    },
    project::{Document, agent_transaction, read_committed},
};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};
type Result<T> = std::result::Result<T, String>;
pub(super) fn tools() -> Vec<Value> {
    let string = || json!({"type":"string"});
    let uint = || json!({"type":"integer","minimum":0});
    let mut specs = vec![];
    let mut tool = |name: &str,
                    description: &str,
                    required: &[&str],
                    fields: &[(&str, Value)],
                    read: bool| {
        let mut props = serde_json::Map::new();
        props.insert("project".into(), string());
        for (k, v) in fields {
            props.insert(k.to_string(), v.clone());
        }
        let mut keys = vec!["project"];
        keys.extend_from_slice(required);
        specs.push(json!({"name":name,"description":description,"annotations":{"readOnlyHint":read,"openWorldHint":false,"destructiveHint":false},"inputSchema":{"type":"object","required":keys,"properties":props,"additionalProperties":false}}));
    };
    let list = || json!({"type":"array","minItems":1,"maxItems":500,"items":{"type":"object"}});
    tool(
        "fc_captions_get",
        "Page source-time and edited-time captions for a take. Includes real review status and stable word IDs.",
        &["take", "lang"],
        &[
            ("take", string()),
            ("lang", string()),
            ("from", json!({"type":"number"})),
            ("to", json!({"type":"number"})),
            ("offset", uint()),
            ("limit", uint()),
        ],
        true,
    );
    tool(
        "fc_captions_edit",
        "Edit text, split, merge or retime by ID. Translation changes stay Needs review. Enablement, export, cut approval and human review are unavailable.",
        &["take", "lang", "ops"],
        &[
            ("take", string()),
            ("lang", string()),
            ("ops", list()),
            ("expectedRevision", uint()),
        ],
        false,
    );
    tool(
        "fc_captions_translate",
        "Write agent translations by caption ID. Human-edited and reviewed lines are protected. Supply sourceHash from the read to reject stale source text.",
        &["take", "lang", "lines"],
        &[
            ("take", string()),
            ("lang", string()),
            ("lines", list()),
            ("expectedRevision", uint()),
        ],
        false,
    );
    tool(
        "fc_transcript_correct",
        "Correct up to three consecutive word IDs per entry, retaining word count and timing.",
        &["take", "corrections"],
        &[
            ("take", string()),
            ("corrections", list()),
            ("expectedRevision", uint()),
        ],
        false,
    );
    tool(
        "fc_cuts_suggest",
        "Propose word-anchored cuts for the creator to review. Existing decisions are protected.",
        &["take", "suggestions"],
        &[
            ("take", string()),
            ("suggestions", list()),
            ("expectedRevision", uint()),
        ],
        false,
    );
    let scope = json!({"type":"string","enum":["app","project"]});
    tool(
        "fc_glossary_get",
        "Read project or app-wide glossary terms.",
        &["scope"],
        &[("scope", scope.clone())],
        true,
    );
    tool(
        "fc_glossary_add",
        "Add a glossary term with an optional alias and translation preservation preference.",
        &["scope", "term"],
        &[
            ("scope", scope),
            (
                "term",
                json!({"type":"object","properties":{"text":string(),"alias":string(),"preserve":{"type":"boolean"}},"required":["text"],"additionalProperties":false}),
            ),
            ("expectedRevision", uint()),
        ],
        false,
    );
    specs
}
fn settings_dir() -> Result<PathBuf> {
    #[cfg(target_os = "macos")]
    let path =
        std::env::var_os("HOME").map(|v| PathBuf::from(v).join("Library/Application Support/Ugli"));
    #[cfg(target_os = "windows")]
    let path = std::env::var_os("APPDATA").map(|v| PathBuf::from(v).join("dev.ugli.ugli"));
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let path = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|v| PathBuf::from(v).join(".config")))
        .map(|p| p.join("dev.ugli.ugli"));
    path.filter(|v| v.is_absolute())
        .ok_or_else(|| "App settings unavailable.".to_owned())
}
fn items<'a>(args: &'a Value, key: &str) -> Result<&'a [Value]> {
    args[key]
        .as_array()
        .filter(|a| !a.is_empty() && a.len() <= 500)
        .map(Vec::as_slice)
        .ok_or_else(|| "Choose between 1 and 500 entries.".to_owned())
}
fn validate_args(name: &str, args: &Value) -> Result<()> {
    let spec = tools()
        .into_iter()
        .find(|v| v["name"] == name)
        .ok_or_else(|| format!("Unknown caption tool `{name}`."))?;
    let schema = &spec["inputSchema"];
    let props = schema["properties"].as_object().unwrap();
    let map = args
        .as_object()
        .ok_or_else(|| "Invalid tool arguments (expected JSON object).".to_owned())?;
    let missing: Vec<&str> = schema["required"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .filter(|k| !map.contains_key(*k))
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "Missing required argument(s) for `{name}`: {}.",
            missing
                .iter()
                .map(|k| format!("`{k}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    for (k, v) in map {
        let Some(field) = props.get(k) else {
            let mut allowed: Vec<&str> = props.keys().map(String::as_str).collect();
            allowed.sort_unstable();
            return Err(format!(
                "Unknown argument `{k}` for `{name}` (allowed: {}).",
                allowed
                    .iter()
                    .map(|a| format!("`{a}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        };
        let expected_type = field["type"].as_str().unwrap_or("value");
        let ok = match expected_type {
            "string" => v
                .as_str()
                .is_some_and(|s| !s.trim().is_empty() && s.len() <= 4096),
            "integer" => v.is_u64(),
            "number" => v.as_f64().is_some_and(|n| n >= 0. && n.is_finite()),
            "object" => v.is_object(),
            "array" => v.is_array(),
            _ => false,
        };
        if !ok {
            return Err(format!(
                "Invalid argument `{k}` for `{name}` (expected non-empty {expected_type})."
            ));
        }
        if let Some(allowed_vals) = field["enum"].as_array()
            && !allowed_vals.contains(v)
        {
            let choices = allowed_vals
                .iter()
                .map(|val| val.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(format!(
                "Invalid argument `{k}` for `{name}` (expected one of: {choices})."
            ));
        }
    }
    Ok(())
}
pub(super) fn call(file: &Path, name: &str, args: &Value) -> Result<Value> {
    validate_args(name, args)?;
    let read =
        || read_committed(file).map_err(|e| format!("Cannot read the selected project: {e}"));
    let result = if name.starts_with("fc_glossary_") && args["scope"] == "app" {
        read()?;
        let term = if name == "fc_glossary_add" {
            Some(
                serde_json::from_value(args["term"].clone())
                    .map_err(|_| "Invalid glossary term.".to_owned())?,
            )
        } else {
            None
        };
        crate::settings::agent_glossary(settings_dir()?.to_string_lossy().into_owned(), term)
            .map_err(|_| "Cannot read or update the app glossary.".to_owned())?
    } else if name == "fc_glossary_get" {
        json!(read()?.captions.glossary)
    } else if name == "fc_captions_get" {
        page(&read()?, args)?
    } else {
        agent_transaction(file, |doc| {
            if args["expectedRevision"]
                .as_u64()
                .is_some_and(|e| e != doc.captions.agent_revision)
            {
                return Err("The project changed. Read it again.".into());
            }
            let before = doc.clone();
            let before_rev = doc.captions.agent_revision;
            mutate(doc, name, args)?;
            if before.project != doc.project
                || before.captions != doc.captions
                || before.cuts != doc.cuts
                || before.words != doc.words
                || before.sentences != doc.sentences
            {
                let label = match name {
                    "fc_captions_edit" => "Edited captions",
                    "fc_captions_translate" => "Translated captions",
                    "fc_transcript_correct" => "Corrected transcript words",
                    "fc_glossary_add" => "Added glossary term",
                    "fc_cuts_suggest" => "Suggested transcript cuts",
                    _ => "Updated captions",
                };
                crate::tools::context::record_revision_transition(
                    &before,
                    doc,
                    before_rev,
                    before_rev + 1,
                    label,
                );
            }
            Ok(json!({"saved":true}))
        })?
    };
    Ok(json!({"content":[{"type":"text","text":result.to_string()}]}))
}
fn take<'a>(doc: &Document, args: &'a Value) -> Result<&'a str> {
    let id = args["take"]
        .as_str()
        .ok_or_else(|| "Select a take.".to_owned())?;
    if !doc
        .project
        .sources()
        .iter()
        .any(|s| s.id.as_uuid().to_string() == id)
    {
        return Err(format!("Unknown take `{id}`."));
    }
    Ok(id)
}
fn page(doc: &Document, args: &Value) -> Result<Value> {
    let take = take(doc, args)?;
    let lang = args["lang"].as_str().unwrap();
    let p = &doc.captions;
    if lang != p.language && !p.translations.contains_key(lang) {
        return Err(format!("Unknown language track `{lang}`."));
    }
    let from = args["from"].as_f64().unwrap_or(0.);
    let to = args["to"].as_f64().unwrap_or(f64::MAX);
    if from >= to {
        return Err("Invalid time range.".to_owned());
    }
    let rows = captions::cues(doc)
        .into_iter()
        .filter(|c| c.source == take && c.end > from && c.start < to)
        .collect::<Vec<_>>();
    let offset = args["offset"].as_u64().unwrap_or(0) as usize;
    let limit = args["limit"].as_u64().unwrap_or(200).clamp(1, 500) as usize;
    let result:Vec<_>=rows.iter().skip(offset).take(limit).map(|c|{
    let hash=captions::source_hash(&c.lines.join("\n"));let line=p.translations.get(lang).and_then(|t|t.get(&c.id));
    let (text,status)=if lang==p.language{(c.lines.clone(),if c.edited{"edited"}else{"original"})}else if let Some(l)=line{
        (l.text.lines().map(str::to_owned).collect(),if l.source_hash!=hash{"out-of-date"}else{l.status.as_str()})
    }else{(vec![],"not-translated")};
    json!({"id":c.id,"lines":text,"start":c.start,"end":c.end,"editStart":c.edit_start,"editEnd":c.edit_end,"wordIds":c.words.iter().map(|w|&w.id).collect::<Vec<_>>(),"removed":c.removed,"status":status,"sourceHash":hash})
 }).collect();
    Ok(
        json!({"rows":result,"offset":offset,"total":rows.len(),"revision":p.agent_revision,"language":lang}),
    )
}
fn mutate(doc: &mut Document, name: &str, args: &Value) -> Result<()> {
    if name == "fc_glossary_add" {
        let term = serde_json::from_value(args["term"].clone())
            .map_err(|_| "Invalid glossary term.".to_owned())?;
        doc.captions = edit::apply(doc, Operation::Glossary { term })
            .map_err(str::to_owned)?
            .0;
        return Ok(());
    }
    let take = take(doc, args)?.to_owned();
    let lang = args["lang"].as_str().unwrap_or_default();
    let allowed: HashSet<_> = doc
        .words
        .iter()
        .filter(|w| w.source_id.as_uuid().to_string() == take)
        .map(|w| w.word_id())
        .collect();
    if name == "fc_transcript_correct" {
        let corrections: Vec<edit::Correction> =
            serde_json::from_value(json!(items(args, "corrections")?))
                .map_err(|_| "Invalid corrections.".to_owned())?;
        if corrections
            .iter()
            .flat_map(|c| &c.word_ids)
            .any(|id| !allowed.contains(id))
        {
            return Err("Word belongs to another take.".to_owned());
        }
        doc.captions = edit::apply(doc, Operation::Correct { corrections })
            .map_err(str::to_owned)?
            .0;
        return Ok(());
    }
    if name == "fc_cuts_suggest" {
        let suggestions = items(args, "suggestions")?;
        let ids: Vec<_> = allowed.iter().cloned().collect();
        if ids.is_empty() {
            return Err("No transcript.".to_owned());
        }
        let mut windows = jobs::windows(doc, Job::CutReview, "", &ids).map_err(str::to_owned)?;
        for s in suggestions {
            let w = windows
                .iter_mut()
                .find(|w| {
                    ["from", "to"].iter().all(|k| {
                        w.data["words"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|word| word["id"] == s[*k])
                    })
                })
                .ok_or_else(|| "Unknown word range.".to_owned())?;
            jobs::apply(
                doc,
                w,
                &json!({"suggestions":[s],"fillerVerdicts":[]}),
                "agent",
            )
            .map_err(str::to_owned)?;
        }
        return Ok(());
    }
    let field = if name == "fc_captions_edit" {
        "ops"
    } else {
        "lines"
    };
    let mut seen = HashSet::new();
    for op in items(args, field)? {
        let id = op["id"]
            .as_str()
            .ok_or_else(|| "Missing caption ID.".to_owned())?;
        let cue = captions::cues(doc)
            .into_iter()
            .find(|c| c.id == id && c.source == take)
            .ok_or_else(|| "Unknown caption in this take.".to_owned())?;
        if name == "fc_captions_translate" || lang != doc.captions.language {
            if lang == doc.captions.language
                || lang == "auto"
                || crate::settings::language(lang).is_none()
            {
                return Err("Choose a translation language.".to_owned());
            }
            if name == "fc_captions_edit" && op["kind"] != "text" {
                return Err("Translation timing follows the original.".to_owned());
            }
            let keys = if name == "fc_captions_edit" {
                vec!["id", "kind", "text", "sourceHash"]
            } else {
                vec!["id", "text", "sourceHash"]
            };
            if !seen.insert(id)
                || op
                    .as_object()
                    .is_none_or(|m| m.keys().any(|k| !keys.contains(&k.as_str())))
            {
                return Err("Invalid translated line.".to_owned());
            }
            let text = op["text"]
                .as_str()
                .filter(|s| edit::clean_text(s))
                .ok_or_else(|| "Empty translation.".to_owned())?;
            let hash = captions::source_hash(&cue.lines.join("\n"));
            if op.get("sourceHash").is_some_and(|v| v != &hash) {
                return Err("Source caption changed.".to_owned());
            }
            let track = doc.captions.translations.entry(lang.into()).or_default();
            if track.get(id).is_some_and(|l| l.status != "needs-review") {
                return Err("This translation was edited or reviewed by a person.".to_owned());
            }
            track.insert(
                id.into(),
                captions::Translation {
                    text: text.into(),
                    source_hash: hash,
                    status: "needs-review".into(),
                    engine: "agent".into(),
                },
            );
        } else {
            let action: Operation = serde_json::from_value(op.clone())
                .map_err(|_| "Invalid caption operation.".to_owned())?;
            if !matches!(
                action,
                Operation::Text { .. }
                    | Operation::Split { .. }
                    | Operation::Merge { .. }
                    | Operation::Timing { .. }
            ) {
                return Err("This action requires a person.".to_owned());
            }
            let is_text = matches!(action, Operation::Text { .. });
            doc.captions = edit::apply(doc, action).map_err(str::to_owned)?.0;
            if is_text && let Some(last) = doc.captions.edits.text.last_mut() {
                last.by = "agent".into();
            }
        }
    }
    Ok(())
}
