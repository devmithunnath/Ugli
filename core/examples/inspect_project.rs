use serde_json::json;
use std::{env, error::Error, path::PathBuf};
use ugli_core::{
    project::read_committed,
    tools::{ToolContext, execute_with_context},
};

fn main() -> Result<(), Box<dyn Error>> {
    let package = PathBuf::from(env::args_os().nth(1).ok_or("pass a .ugli directory")?);
    let mut document = read_committed(&package)?;
    let revision = document.captions.agent_revision;
    let context = ToolContext {
        project_path: Some(&package),
        ..ToolContext::default()
    };
    let result = execute_with_context(
        &mut document,
        revision,
        "get_project_summary",
        &json!({}),
        &context,
    )
    .map_err(|error| format!("{}: {}", error.code, error.message))?;
    println!("{}", serde_json::to_string_pretty(&result.payload)?);
    Ok(())
}
