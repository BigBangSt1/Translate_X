use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};
use tokio::sync::mpsc;
use translate_x_core::html_packer::{pack_and_qa, PackOptions};
use translate_x_core::pdf_export::export_html_to_pdf;
use translate_x_core::{AppConfig, LayoutMode, LlmProvider, TranslationPipeline};

#[derive(Parser)]
#[command(
    name = "translate_x_cli",
    about = "Translate_X — Dịch PDF sang tiếng Việt giữ bố cục (quy trình Luka-Loop bằng Rust)"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Tạo tệp cấu hình mẫu JSON
    InitConfig {
        #[arg(long, default_value = "translate_x_config.json")]
        out: PathBuf,
    },
    /// Dịch một tệp PDF sang HTML tự chứa (và tùy chọn xuất thêm PDF)
    Translate {
        #[arg(long)]
        pdf: PathBuf,
        #[arg(long, default_value = "output")]
        out: PathBuf,
        #[arg(long, default_value = "translate_x_config.json")]
        config: PathBuf,
        #[arg(long)]
        api_key: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        export_pdf: bool,
        #[arg(long)]
        translate_figures: bool,
        /// Chế độ bố cục: `token-saver` (mặc định, 0 token bố cục) hoặc `vision`
        #[arg(long, default_value = "token-saver")]
        mode: String,
    },
    /// Đóng gói ảnh Base64 và chạy 9 cổng Auto-QA cho một tệp draft.html có sẵn
    Pack {
        #[arg(long)]
        html: PathBuf,
        #[arg(long)]
        out: PathBuf,
        #[arg(long, default_value_t = 95)]
        jpeg_quality: u8,
        #[arg(long, default_value_t = 1400)]
        max_width: u32,
        #[arg(long)]
        clean_work: bool,
    },
    /// Xuất tệp HTML tự chứa sang PDF bằng Microsoft Edge / Chrome headless
    ExportPdf {
        #[arg(long)]
        html: PathBuf,
        #[arg(long)]
        pdf: PathBuf,
    },
    /// Kiểm tra chế độ Tiết kiệm token (0 LLM token): trích IR PDFium & dựng draft.html
    ExtractIr {
        #[arg(long)]
        pdf: PathBuf,
        #[arg(long, default_value = "work")]
        out_dir: PathBuf,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::InitConfig { out } => {
            let cfg = AppConfig::default();
            cfg.save(&out)?;
            println!("Đã tạo tệp cấu hình mẫu tại: {}", out.display());
        }
        Commands::Translate {
            pdf,
            out,
            config,
            api_key,
            model,
            export_pdf,
            translate_figures,
            mode,
        } => {
            let mut cfg = if config.exists() {
                AppConfig::load(&config)?
            } else {
                AppConfig::default()
            };
            cfg.layout_mode = match mode.to_lowercase().as_str() {
                "vision" | "luka" => LayoutMode::VisionLukaLoop,
                _ => LayoutMode::TokenSaver,
            };
            if let Some(k) = api_key {
                cfg.api_key = k;
            } else if cfg.api_key.trim().is_empty() {
                match cfg.provider {
                    LlmProvider::Gemini => {
                        if let Ok(env_key) = std::env::var("GEMINI_API_KEY") {
                            cfg.api_key = env_key;
                        }
                    }
                    LlmProvider::OpenRouter => {
                        if let Ok(env_key) = std::env::var("OPENROUTER_API_KEY") {
                            cfg.api_key = env_key;
                        }
                    }
                    LlmProvider::OpenAiCompatible => {}
                }
            }
            if let Some(m) = model {
                cfg.model = m;
            }
            if export_pdf {
                cfg.export_pdf = true;
            }
            if translate_figures {
                cfg.translate_figures = true;
            }

            let (tx, mut rx) = mpsc::unbounded_channel::<translate_x_core::PipelineEvent>();
            let printer = tokio::spawn(async move {
                while let Some(ev) = rx.recv().await {
                    println!("[{:>3}%] {}", (ev.progress * 100.0).round() as u32, ev.message);
                }
            });

            let pipeline = TranslationPipeline::new(cfg);
            let report = pipeline.run(&pdf, &out, Some(tx)).await?;
            let _ = printer.await;

            println!("\n=== KẾT QUẢ KIỂM ĐỊNH AUTO-QA ===");
            println!(
                "Trạng thái: {} | Ảnh nhúng: {} | Bảng: {} | LaTeX: {} | Liên kết gãy: {}",
                if report.passed { "ĐẠT" } else { "LỖI" },
                report.embedded_images,
                report.tables,
                if report.has_latex { "Có" } else { "Không" },
                report.broken_anchors
            );
            if let Some(html_path) = report.output_html {
                println!("HTML đầu ra: {}", html_path.display());
            }
            if let Some(pdf_path) = report.output_pdf {
                println!("PDF đầu ra:  {}", pdf_path.display());
            }
        }
        Commands::Pack {
            html,
            out,
            jpeg_quality,
            max_width,
            clean_work,
        } => {
            let clean_work_dir = if clean_work {
                html.parent().map(PathBuf::from)
            } else {
                None
            };
            let report = pack_and_qa(
                &html,
                &out,
                &PackOptions {
                    jpeg_quality,
                    max_image_width: max_width,
                    clean_work_dir,
                },
            )?;
            println!(
                "[QA PASS] Ảnh nhúng: {} | Bảng: {} | Tiết kiệm: {} KB",
                report.embedded_images,
                report.tables,
                report.saved_bytes / 1024
            );
            if let Some(final_html) = report.output_html {
                println!("Đã xuất: {}", final_html.display());
            }
        }
        Commands::ExportPdf { html, pdf } => {
            let out = export_html_to_pdf(&html, &pdf).await?;
            println!("Đã xuất PDF: {}", out.display());
        }
        Commands::ExtractIr { pdf, out_dir } => {
            use translate_x_core::html_packer::sanitize_ascii_slug;
            use translate_x_core::layout_ir::{extract_layout_ir, render_backgrounds, render_ir_to_html};
            let assets_dir = out_dir.join("assets");
            let ir = extract_layout_ir(&pdf, &assets_dir)?;
            let numbers: Vec<u32> = ir.pages.iter().map(|p| p.page).collect();
            render_backgrounds(&pdf, &out_dir, &numbers)?;
            let total_blocks: usize = ir.pages.iter().map(|p| p.blocks.len()).sum();
            let total_figs: usize = ir.pages.iter().map(|p| p.figures.len()).sum();
            let slug = sanitize_ascii_slug(
                pdf.file_stem().and_then(|s| s.to_str()).unwrap_or("doc"),
                55,
            );
            let html = render_ir_to_html(&ir, &slug);
            let draft_path = out_dir.join("draft.html");
            std::fs::create_dir_all(&out_dir)?;
            std::fs::write(&draft_path, html)?;
            std::fs::write(
                out_dir.join("ir.json"),
                serde_json::to_string_pretty(&ir)?,
            )?;
            println!(
                "[IR OK — 0 TOKEN] Trang: {} | Khối text: {} | Hình: {} | Draft: {}",
                ir.total_pages,
                total_blocks,
                total_figs,
                draft_path.display()
            );
        }
    }

    Ok(())
}
