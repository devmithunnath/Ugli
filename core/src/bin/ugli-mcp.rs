fn find_subcommand(args: &[String]) -> Option<&str> {
    let mut i = 1usize;
    while i < args.len() {
        let tok = args[i].as_str();
        if tok == "--product"
            || tok == "--profile"
            || tok == "--http"
            || tok == "--token"
            || tok == ugli_core::agent_server::hot_reload::RESUME_ARG
        {
            i += 2;
            continue;
        }
        if tok.starts_with("--product=") || tok.starts_with("--profile=") {
            i += 1;
            continue;
        }
        if matches!(tok, "setup" | "--setup" | "--doctor") {
            return Some(tok);
        }
        i += 1;
    }
    None
}

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        let profile = ugli_core::agent_server::McpProfile::from_env_and_args(&args)
            .map(|p| match p {
                ugli_core::agent_server::McpProfile::Lite => "composite",
                ugli_core::agent_server::McpProfile::Compact => "compact",
                ugli_core::agent_server::McpProfile::Full => "full",
            })
            .unwrap_or("full");
        println!(
            "ugli-mcp {} (profile: {profile})",
            ugli_core::release_version()
        );
        return Ok(());
    }
    match find_subcommand(&args) {
        Some("--doctor") => return ugli_core::setup_wizard::run_doctor_cli(&args),
        Some("setup" | "--setup") => return ugli_core::setup_wizard::run_setup_cli(&args),
        _ => {}
    }

    let profile = ugli_core::agent_server::McpProfile::from_env_and_args(&args)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    if let Some(pos) = args.iter().position(|a| a == "--http") {
        let addr = args
            .get(pos + 1)
            .map(String::as_str)
            .unwrap_or("127.0.0.1:47291");
        let token = args
            .iter()
            .position(|a| a == "--token")
            .and_then(|i| args.get(i + 1).cloned())
            .or_else(|| std::env::var("UGLI_MCP_TOKEN").ok())
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Pass --token <secret> or set UGLI_MCP_TOKEN for --http mode",
                )
            })?;
        return ugli_core::agent_server::serve_http_with_profile(addr, &token, profile);
    }
    let resume_state = args
        .iter()
        .position(|a| a == ugli_core::agent_server::hot_reload::RESUME_ARG)
        .and_then(|i| args.get(i + 1))
        .map(std::path::PathBuf::from);
    ugli_core::agent_server::serve_with_profile_resumable(profile, resume_state.as_deref())
}
