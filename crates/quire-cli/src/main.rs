use clap::{Parser, Subcommand};
use quire_engine::{
    DiagnosticCategory, PageDiagnostics, PdfDocument, RenderOptions, RenderWorker,
    build_sample_pdf, parse_content_stream, render_page,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

#[derive(Parser)]
#[command(
    name = "quire-cli",
    about = "Pure-Rust PDF parser, diagnostic inspector, and vector renderer (Phase 1 & 2)"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Generate a self-contained sample PDF exercising Phase 1 graphics and Phase 2 diagnostics
    GenSample {
        /// Output PDF path
        output: PathBuf,
    },
    /// Inspect PDF metadata, resources, content stream ops, and unsupported features
    Inspect {
        /// Input PDF path
        input: PathBuf,
        /// 1-based page number to inspect
        #[arg(long, default_value_t = 1)]
        page: usize,
        /// Dump decoded content stream operators line by line
        #[arg(long)]
        dump_stream: bool,
    },
    /// Render a PDF page to a PNG image via the background render worker
    Render {
        /// Input PDF path
        input: PathBuf,
        /// 1-based page number to render
        #[arg(long, default_value_t = 1)]
        page: usize,
        /// Output resolution in DPI
        #[arg(long, default_value_t = 150.0)]
        dpi: f32,
        /// Output PNG path
        #[arg(short, long)]
        output: PathBuf,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Err(err) = run(cli) {
        eprintln!("error: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    match cli.command {
        Commands::GenSample { output } => {
            ensure_parent_dir(&output)?;
            let bytes = build_sample_pdf();
            fs::write(&output, &bytes)?;
            println!("Wrote sample PDF ({} bytes) to {}", bytes.len(), output.display());
        }
        Commands::Inspect {
            input,
            page,
            dump_stream,
        } => {
            let doc = PdfDocument::open(&input)?;
            let page_index = page_number_to_index(page, doc.page_count())?;
            let info = doc.page(page_index)?;

            println!("File:       {}", input.display());
            println!("PDF ver:    {}", doc.version);
            println!("XRef kind:  {}", doc.xref_kind());
            println!("Encrypted:  {}", if doc.is_encrypted() { "yes" } else { "no" });
            println!("Pages:      {}", doc.page_count());
            println!();
            println!("Page {}/{} Info:", page, doc.page_count());
            println!(
                "  MediaBox: [{:.2}, {:.2}, {:.2}, {:.2}] ({:.2} x {:.2} pt)",
                info.media_box.x0,
                info.media_box.y0,
                info.media_box.x1,
                info.media_box.y1,
                info.media_box.width(),
                info.media_box.height()
            );
            if let Some(cb) = info.crop_box {
                println!(
                    "  CropBox:  [{:.2}, {:.2}, {:.2}, {:.2}] ({:.2} x {:.2} pt)",
                    cb.x0,
                    cb.y0,
                    cb.x1,
                    cb.y1,
                    cb.width(),
                    cb.height()
                );
            }
            println!("  Rotate:   {} deg", info.rotate);

            let res = doc.summarize_resources(page_index);
            println!();
            println!("Resources:");
            print_resource_list("Fonts", &res.fonts);
            print_resource_list("XObjects", &res.xobjects);
            print_resource_list("ColorSpaces", &res.color_spaces);

            if dump_stream {
                let mut stream_diag = PageDiagnostics::new();
                let bytes = doc.page_content_bytes(page_index, &mut stream_diag)?;
                let ops = parse_content_stream(&bytes, &mut stream_diag);
                println!();
                println!("Decoded content stream ({} ops):", ops.len());
                for (i, op) in ops.iter().enumerate() {
                    println!("  {:4}: {op}", i + 1);
                }
            }

            let rendered = render_page(
                &doc,
                page_index,
                &RenderOptions {
                    dpi: 72.0,
                    ..RenderOptions::default()
                },
            )?;
            println!();
            println!("Diagnostics:");
            println!(
                "  Operators executed: {}/{}",
                rendered.diagnostics.executed_ops, rendered.diagnostics.total_ops
            );

            let unsupported = rendered.diagnostics.sorted_unsupported();
            if unsupported.is_empty() {
                println!("  Unsupported features: none");
            } else {
                println!("  Unsupported features (sorted by frequency):");
                println!("  {:<16} {:<24} {:>6}", "Category", "Name", "Count");
                println!("  {:-<16} {:-<24} {:-<6}", "", "", "");
                for ((cat, name), count) in unsupported {
                    let label = match cat {
                        DiagnosticCategory::Operator => "Operator",
                        DiagnosticCategory::Filter => "Filter",
                        DiagnosticCategory::ColorSpace => "ColorSpace",
                        DiagnosticCategory::FontSubtype => "FontSubtype",
                        DiagnosticCategory::XObjectSubtype => "XObjectSubtype",
                        DiagnosticCategory::Other => "Other",
                    };
                    println!("  {label:<16} {name:<24} {count:>6}");
                }
            }

            if !rendered.diagnostics.warnings.is_empty() {
                println!("  Warnings:");
                for w in &rendered.diagnostics.warnings {
                    println!("    ! {w}");
                }
            }
        }
        Commands::Render {
            input,
            page,
            dpi,
            output,
        } => {
            let doc = Arc::new(PdfDocument::open(&input)?);
            let page_index = page_number_to_index(page, doc.page_count())?;
            let worker = RenderWorker::spawn(doc, 8);
            let rendered = worker.request_render(
                page_index,
                RenderOptions {
                    dpi,
                    ..RenderOptions::default()
                },
            )?;
            let png_bytes = rendered.encode_png()?;
            ensure_parent_dir(&output)?;
            fs::write(&output, &png_bytes)?;

            println!(
                "Rendered page {page} at {dpi} DPI -> {} ({}x{} px, {} bytes)",
                output.display(),
                rendered.width,
                rendered.height,
                png_bytes.len()
            );
            println!("{}", rendered.diagnostics.format_summary());
        }
    }
    Ok(())
}

fn page_number_to_index(page: usize, total: usize) -> Result<usize, String> {
    if total == 0 {
        return Err("document has no pages".to_string());
    }
    if page == 0 || page > total {
        return Err(format!(
            "page {page} out of range (valid range: 1..={total})"
        ));
    }
    Ok(page - 1)
}

fn print_resource_list(label: &str, items: &[(String, String)]) {
    if items.is_empty() {
        println!("  {label}: (none)");
    } else {
        println!("  {label}:");
        for (name, desc) in items {
            println!("    /{name}: {desc}");
        }
    }
}

fn ensure_parent_dir(path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    Ok(())
}
