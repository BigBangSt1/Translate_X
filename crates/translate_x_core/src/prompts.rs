/// Embedded prompt rules adapted directly from `skill-luka-loop`.
pub const SI_TRANSLATION: &str = include_str!("../../../prompts/si_translation.md");
pub const SI_LAYOUT: &str = include_str!("../../../prompts/si_layout.md");
pub const SI_FIGURE: &str = include_str!("../../../prompts/si_figure.md");
pub const THEME_BASE_CSS: &str = include_str!("../../../prompts/theme_base.css");

pub fn translation_system_prompt() -> String {
    format!(
        "{SI_TRANSLATION}\n\n\
        --- QUY TẮC ĐẦU RA ---\n\
        Chỉ trả về nội dung Markdown đã dịch bọc trong cặp thẻ <!-- p:N --> ... <!-- /p:N -->.\n\
        Không thêm lời mở đầu, không bọc toàn bộ câu trả lời trong ```markdown."
    )
}

pub fn layout_system_prompt() -> String {
    format!(
        "{SI_LAYOUT}\n\n\
        --- QUY TẮC ĐẦU RA ---\n\
        Chỉ trả về các khối <section id=\"pdf-page-N\" class=\"pdf-page\" data-page=\"N\">...</section> \
        (kèm <style> scoped #pdf-page-N nếu thực sự cần). Không viết <!DOCTYPE>, <html>, <head>, <body>, \
        không bọc trong ```html."
    )
}

pub fn figure_system_prompt() -> String {
    SI_FIGURE.to_string()
}

pub fn build_theme_head(title_ascii: &str, has_latex: bool) -> String {
    let mathjax = if has_latex {
        "\n    <script id=\"MathJax-script\" async src=\"https://cdn.jsdelivr.net/npm/mathjax@3.2.2/es5/tex-mml-chtml.js\"></script>"
    } else {
        ""
    };

    format!(
        r#"<!DOCTYPE html>
<html lang="vi">
<head>
    <meta charset="UTF-8">
    <meta name="viewport" content="width=device-width, initial-scale=1.0">
    <title>{title_ascii}</title>{mathjax}
    <style>
{THEME_BASE_CSS}
    </style>
</head>
"#
    )
}
