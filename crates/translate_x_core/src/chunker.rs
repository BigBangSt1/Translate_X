use std::collections::HashSet;
use std::path::Path;

use regex::Regex;

use crate::error::{Result, TranslateError};
use crate::glossary::Glossary;
use crate::models::{ChunkCheckReport, ChunkEntry, ChunkManifest, ChunkPlan, Manifest};

/// Splits a `Manifest` into balanced chunks of at most `max_pages` pages each,
/// attaching a 1-page lookahead for cross-page split sentences (except the final chunk).
pub fn plan_chunks(manifest: &Manifest, out_dir: &Path, max_pages: u32) -> Result<ChunkPlan> {
    if manifest.total_pages == 0 {
        return Err(TranslateError::ChunkValidation(
            "PDF has 0 pages.".to_string(),
        ));
    }
    let max_pages = max_pages.clamp(5, 50);
    std::fs::create_dir_all(out_dir)?;

    let total = manifest.total_pages;
    let num_chunks = total.div_ceil(max_pages);
    let base_size = total / num_chunks;
    let remainder = total % num_chunks;

    let mut chunks = Vec::with_capacity(num_chunks as usize);
    let mut cursor = 1u32;

    for i in 0..num_chunks {
        let idx = i + 1;
        let size = base_size + u32::from(i < remainder);
        let start_page = cursor;
        let end_page = (cursor + size - 1).min(total);
        cursor = end_page + 1;

        let lookahead_page = if end_page < total {
            Some(end_page + 1)
        } else {
            None
        };

        let id = format!("chunk_{idx:02}");
        let manifest_file = format!("work/chunks/{id}_manifest.json");
        let md_file = format!("work/chunks/{id}.md");
        let html_file = format!("work/chunks/{id}_sections.html");
        let prev_md_file = if i > 0 {
            Some(format!("work/chunks/chunk_{i:02}.md"))
        } else {
            None
        };

        let chunk_manifest = ChunkManifest {
            id: id.clone(),
            start_page,
            end_page,
            lookahead_page,
            scanned_pages: manifest
                .scanned_pages
                .iter()
                .copied()
                .filter(|&p| (start_page..=end_page).contains(&p))
                .collect(),
            manual_crop_pages: manifest
                .manual_crop_pages
                .iter()
                .copied()
                .filter(|&p| (start_page..=end_page).contains(&p))
                .collect(),
            figures: manifest
                .figures
                .iter()
                .filter(|f| (start_page..=end_page).contains(&f.page))
                .cloned()
                .collect(),
            md_file: md_file.clone(),
            html_file: html_file.clone(),
            prev_md_file: prev_md_file.clone(),
        };

        let cm_path = out_dir.join(format!("{id}_manifest.json"));
        std::fs::write(&cm_path, serde_json::to_string_pretty(&chunk_manifest)?)?;

        chunks.push(ChunkEntry {
            id,
            start_page,
            end_page,
            lookahead_page,
            manifest_file,
            md_file,
            html_file,
            prev_md_file,
        });
    }

    let plan = ChunkPlan {
        pdf: manifest.pdf.clone(),
        total_pages: total,
        max_pages,
        chunks,
    };

    let plan_path = out_dir.join("plan.json");
    std::fs::write(&plan_path, serde_json::to_string_pretty(&plan)?)?;

    Ok(plan)
}

/// Validates that all translated chunk Markdown files cover pages `1..=total_pages`,
/// checks whether LaTeX math is present, counts `[FIG-LABELS]` blocks and glossary entries.
pub fn check_chunks(
    base_dir: &Path,
    plan: &ChunkPlan,
    glossary_path: Option<&Path>,
) -> Result<ChunkCheckReport> {
    let page_open_re = Regex::new(r"<!--\s*p:(\d+)\s*-->")?;
    let fig_label_re = Regex::new(r"(?s)\[FIG-LABELS\].*?\[/FIG-LABELS\]")?;

    let mut covered = HashSet::new();
    let mut ok_chunks = 0usize;
    let mut has_latex = false;
    let mut fig_label_blocks = 0usize;

    for chunk in &plan.chunks {
        let md_path = base_dir.join(&chunk.md_file);
        if !md_path.exists() {
            continue;
        }
        let text = std::fs::read_to_string(&md_path)?;
        if text.contains("\\(") || text.contains("\\[") {
            has_latex = true;
        }
        fig_label_blocks += fig_label_re.find_iter(&text).count();

        let mut chunk_pages = HashSet::new();
        for cap in page_open_re.captures_iter(&text) {
            if let Ok(p) = cap[1].parse::<u32>() {
                if (chunk.start_page..=chunk.end_page).contains(&p) {
                    chunk_pages.insert(p);
                    covered.insert(p);
                }
            }
        }
        let expected_len = (chunk.end_page - chunk.start_page + 1) as usize;
        if chunk_pages.len() == expected_len {
            ok_chunks += 1;
        }
    }

    let missing_pages: Vec<u32> = (1..=plan.total_pages)
        .filter(|p| !covered.contains(p))
        .collect();

    let glossary_entries = if let Some(gp) = glossary_path {
        Glossary::load_or_empty(gp)?.len()
    } else {
        0
    };

    Ok(ChunkCheckReport {
        total_chunks: plan.chunks.len(),
        ok_chunks,
        total_pages: plan.total_pages,
        covered_pages: covered.len() as u32,
        missing_pages,
        has_latex,
        fig_label_blocks,
        glossary_entries,
    })
}

/// Extracts the last page block (`<!-- p:N --> ... <!-- /p:N -->`) from a chunk Markdown file
/// so the next chunk can maintain continuity across chunk boundaries.
pub fn extract_last_page_block(md: &str, page: u32) -> Option<String> {
    let start_marker = format!("<!-- p:{page} -->");
    let end_marker = format!("<!-- /p:{page} -->");
    let start = md.find(&start_marker)?;
    let end = md[start..].find(&end_marker)? + start + end_marker.len();
    Some(md[start..end].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn balanced_chunk_planning() {
        let dir = std::env::temp_dir().join("translate_x_chunk_test");
        let _ = std::fs::remove_dir_all(&dir);
        let manifest = Manifest {
            pdf: "sample.pdf".to_string(),
            dpi: 180,
            total_pages: 45,
            scanned_pages: vec![3],
            manual_crop_pages: vec![],
            figures: vec![],
        };
        let plan = plan_chunks(&manifest, &dir, 20).unwrap();
        assert_eq!(plan.chunks.len(), 3);
        assert_eq!(plan.chunks[0].start_page, 1);
        assert_eq!(plan.chunks[0].end_page, 15);
        assert_eq!(plan.chunks[0].lookahead_page, Some(16));
        assert_eq!(plan.chunks[1].start_page, 16);
        assert_eq!(plan.chunks[1].end_page, 30);
        assert_eq!(plan.chunks[2].start_page, 31);
        assert_eq!(plan.chunks[2].end_page, 45);
        assert_eq!(plan.chunks[2].lookahead_page, None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
