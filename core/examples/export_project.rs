//! Local QA helper: cargo run -p ugli-core --example export_project -- PACKAGE RESOURCES OUTPUT
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 4 {
        return Err("expected PACKAGE RESOURCES OUTPUT".into());
    }
    let loaded = ugli_core::project::load(std::path::Path::new(&args[1]))?;
    let export = ugli_core::export::prepare(
        &loaded.document,
        0,
        &std::path::Path::new(&args[2]).canonicalize()?,
    )?;
    let summary = export.summary();
    export.write(args[3].clone(), false)?;
    println!(
        "{} sources, {} clips, {} flicks; {} unreviewed",
        summary.source_count, summary.clip_count, summary.duration_flicks, summary.unreviewed_count
    );
    Ok(())
}
