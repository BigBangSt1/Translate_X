//! API keys kept in a `.env` file.

use std::path::Path;

use crate::error::{Result, TranslateError};

/// The key named `name`: from the file at `path`, else from the process environment.
/// An empty value counts as not set.
pub fn lookup(path: &Path, name: &str) -> Result<Option<String>> {
    let in_file = read(path)?
        .lines()
        .rev()
        .find_map(|line| value_of(line, name))
        .filter(|v| !v.is_empty());
    Ok(in_file.or_else(|| std::env::var(name).ok().filter(|v| !v.trim().is_empty())))
}

/// Sets `name` in the file at `path`, keeping every other line. Creates the file if needed.
pub fn set(path: &Path, name: &str, value: &str) -> Result<()> {
    if value.contains(['\r', '\n']) {
        return Err(TranslateError::Config("API key không được chứa dấu xuống dòng.".to_string()));
    }
    let old = read(path)?;
    let quote = match value {
        v if !v.contains(['#', ' ', '"', '\'']) => "",
        v if !v.contains('"') => "\"",
        _ => "'",
    };
    let entry = format!("{name}={quote}{value}{quote}");

    let mut lines = Vec::new();
    let mut written = false;
    for line in old.lines() {
        if value_of(line, name).is_none() {
            lines.push(line);
        } else if !written {
            lines.push(&entry);
            written = true;
        }
    }
    if !written {
        lines.push(&entry);
    }
    let newline = if old.contains("\r\n") { "\r\n" } else { "\n" };
    let mut text = lines.join(newline);
    text.push_str(newline);
    // A half-written file would lose the other keys.
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// The file's text without a byte order mark; empty if there is no file.
fn read(path: &Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text.trim_start_matches('\u{feff}').to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        // The message must not quote the file: it holds keys.
        Err(e) => Err(TranslateError::Config(format!(
            "Không đọc được {} (cần lưu dạng UTF-8): {e}",
            path.display()
        ))),
    }
}

/// The value `line` gives to `name`, if it is an assignment to it.
fn value_of(line: &str, name: &str) -> Option<String> {
    let line = line.trim();
    let line = line.strip_prefix("export ").unwrap_or(line);
    let (key, value) = line.split_once('=')?;
    if key.trim() != name {
        return None;
    }
    let value = value.trim();
    for quote in ['"', '\''] {
        if let Some(rest) = value.strip_prefix(quote) {
            if let Some((inner, _)) = rest.split_once(quote) {
                return Some(inner.to_string());
            }
        }
    }
    Some(value.split(" #").next().unwrap_or_default().trim_end().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::tests::temp_dir;

    fn folder(name: &str) -> std::path::PathBuf {
        let dir = temp_dir(name);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    const NAME: &str = "TRANSLATE_X_TEST_KEY";

    fn file(content: &str) -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = folder(&format!("env_file_f{n}")).join(".env");
        std::fs::write(&path, content).unwrap();
        path
    }

    #[test]
    fn reads_the_usual_dotenv_spellings() {
        for line in [
            "TRANSLATE_X_TEST_KEY=abc",
            "  TRANSLATE_X_TEST_KEY = abc  ",
            "TRANSLATE_X_TEST_KEY=\"abc\"",
            "TRANSLATE_X_TEST_KEY='abc'",
            "export TRANSLATE_X_TEST_KEY=abc",
            "TRANSLATE_X_TEST_KEY=abc # ghi chú",
            "\u{feff}TRANSLATE_X_TEST_KEY=abc",
            "OTHER=1\r\nTRANSLATE_X_TEST_KEY=abc\r\n",
        ] {
            assert_eq!(lookup(&file(line), NAME).unwrap().as_deref(), Some("abc"), "{line:?}");
        }
    }

    #[test]
    fn a_missing_file_comment_or_empty_value_means_no_key() {
        assert_eq!(lookup(&folder("env_file_2").join(".env"), NAME).unwrap(), None);
        assert_eq!(lookup(&file("# TRANSLATE_X_TEST_KEY=abc"), NAME).unwrap(), None);
        assert_eq!(lookup(&file("TRANSLATE_X_TEST_KEY="), NAME).unwrap(), None);
    }

    #[test]
    fn the_file_wins_over_the_environment() {
        std::env::set_var("TRANSLATE_X_TEST_ENV_KEY", "from-env");
        let name = "TRANSLATE_X_TEST_ENV_KEY";
        assert_eq!(lookup(&file(""), name).unwrap().as_deref(), Some("from-env"));
        let path = file("TRANSLATE_X_TEST_ENV_KEY=from-file");
        assert_eq!(lookup(&path, name).unwrap().as_deref(), Some("from-file"));
    }

    #[test]
    fn setting_a_key_keeps_the_other_lines() {
        let path = file("# mine\nOTHER=1\nTRANSLATE_X_TEST_KEY=old\nLAST=2\n");
        set(&path, NAME, "new").unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# mine\nOTHER=1\nTRANSLATE_X_TEST_KEY=new\nLAST=2\n"
        );
    }

    #[test]
    fn setting_a_key_creates_the_file_and_survives_odd_characters() {
        let path = folder("env_file_3").join(".env");
        set(&path, NAME, "a #b").unwrap();
        assert_eq!(lookup(&path, NAME).unwrap().as_deref(), Some("a #b"));
    }

    #[test]
    fn an_unreadable_file_is_an_error_and_is_left_alone() {
        let path = folder("env_file_4").join(".env");
        let utf16 = [0xff, 0xfe, b'A', 0];
        std::fs::write(&path, utf16).unwrap();
        assert!(lookup(&path, NAME).is_err());
        assert!(set(&path, NAME, "new").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), utf16);
    }
}
