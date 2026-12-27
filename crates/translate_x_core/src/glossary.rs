use std::collections::HashSet;
use std::path::Path;

use crate::error::Result;

/// Manages the cumulative terminology glossary (`work/glossary.md`) for multi-chunk translation.
#[derive(Debug, Default, Clone)]
pub struct Glossary {
    entries: Vec<String>,
    seen_keys: HashSet<String>,
}

impl Glossary {
    pub fn new() -> Self {
        Self::default()
    }

    /// Loads an existing `glossary.md` file if present.
    pub fn load_or_empty(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::new());
        }
        let raw = std::fs::read_to_string(path)?;
        Ok(Self::from_markdown(&raw))
    }

    pub fn from_markdown(md: &str) -> Self {
        let mut g = Self::new();
        for line in md.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("- ") && (trimmed.contains("→") || trimmed.contains("->")) {
                g.push_entry(trimmed);
            }
        }
        g
    }

    /// Appends a new glossary line without overwriting previously locked entries.
    pub fn push_entry(&mut self, line: &str) -> bool {
        let normalized = line.trim();
        let content = normalized.strip_prefix("- ").unwrap_or(normalized).trim();
        if content.is_empty() {
            return false;
        }
        let key = content
            .split('→')
            .next()
            .or_else(|| content.split("->").next())
            .unwrap_or(content)
            .trim()
            .to_lowercase();
        if key.is_empty() || self.seen_keys.contains(&key) {
            return false;
        }
        self.seen_keys.insert(key);
        self.entries.push(format!("- {content}"));
        true
    }

    /// Merges new entries from a Markdown snippet emitted by the LLM (append-only).
    pub fn merge_markdown(&mut self, md: &str) -> usize {
        let mut added = 0;
        for line in md.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("- ") && (trimmed.contains("→") || trimmed.contains("->")) {
                if self.push_entry(trimmed) {
                    added += 1;
                }
            }
        }
        added
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn to_markdown(&self) -> String {
        if self.entries.is_empty() {
            return String::new();
        }
        let mut out = String::from("# Bảng Thuật Ngữ Lũy Tiến (Glossary)\n\n");
        for entry in &self.entries {
            out.push_str(entry);
            out.push('\n');
        }
        out
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        std::fs::write(path, self.to_markdown())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_only_no_overwrite() {
        let mut g = Glossary::new();
        assert!(g.push_entry("- step response → đáp ứng bậc thang"));
        assert!(!g.push_entry("- Step Response → phản hồi bước"));
        assert_eq!(g.len(), 1);
        assert!(g.to_markdown().contains("đáp ứng bậc thang"));
    }
}
