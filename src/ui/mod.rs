//! The web console: one page, put together from the files of this folder.
//!
//! `index.html` refers to the style sheet and the scripts like any page, so it can be edited and opened as
//! it is. The server sends them inside the page.

use std::sync::OnceLock;

const INDEX: &str = include_str!("index.html");
const STYLE: &str = include_str!("style.css");
const SCRIPTS: [(&str, &str); 5] = [
    ("app.js", include_str!("app.js")),
    ("summary.js", include_str!("summary.js")),
    ("psi.js", include_str!("psi.js")),
    ("qa.js", include_str!("qa.js")),
    ("data.js", include_str!("data.js")),
];

/// The page with everything it needs.
pub fn page() -> &'static str {
    static PAGE: OnceLock<String> = OnceLock::new();
    PAGE.get_or_init(|| {
        let link = r#"<link rel="stylesheet" href="style.css">"#;
        let mut page = INDEX.replace(link, &format!("<style>\n{STYLE}</style>"));
        for (name, script) in SCRIPTS {
            page = page.replace(&format!(r#"<script src="{name}"></script>"#), &format!("<script>\n{script}</script>"));
        }
        page
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_needs_no_other_file() {
        let page = page();
        assert!(!page.contains("<script src=") && !page.contains("<link "));
        assert!(page.contains(STYLE));
        for (name, script) in SCRIPTS {
            assert_eq!(page.matches(script).count(), 1, "{name}");
        }
    }
}
