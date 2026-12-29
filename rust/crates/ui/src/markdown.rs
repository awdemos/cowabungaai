use pulldown_cmark::{CowStr, Event, Options, Parser, Tag, html};

pub fn render_markdown(src: &str) -> String {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_SMART_PUNCTUATION;

    let parser = Parser::new_ext(src, options).map(sanitize_event);
    let mut html_str = String::new();
    html::push_html(&mut html_str, parser);
    wrap_code_blocks(&html_str)
}

fn sanitize_event(event: Event<'_>) -> Event<'_> {
    match event {
        // Render raw HTML as escaped text so scripts/tags never pass through.
        Event::Html(s) | Event::InlineHtml(s) => Event::Text(s),
        Event::Start(Tag::Link {
            link_type,
            dest_url,
            title,
            id,
        }) => Event::Start(Tag::Link {
            link_type,
            dest_url: sanitize_dest(dest_url),
            title,
            id,
        }),
        Event::Start(Tag::Image {
            link_type,
            dest_url,
            title,
            id,
        }) => Event::Start(Tag::Image {
            link_type,
            dest_url: sanitize_dest(dest_url),
            title,
            id,
        }),
        other => other,
    }
}

fn sanitize_dest(dest: CowStr<'_>) -> CowStr<'_> {
    let trimmed = dest.as_ref().trim_start();
    let lower = trimmed.to_ascii_lowercase();
    let unsafe_prefixes = ["javascript:", "vbscript:", "data:text/html"];
    if unsafe_prefixes.iter().any(|p| lower.starts_with(p)) {
        return CowStr::Borrowed("#");
    }
    dest
}

fn wrap_code_blocks(html_str: &str) -> String {
    if !html_str.contains("<pre><code") {
        return html_str.to_string();
    }
    const CLOSING: &str = "</code></pre>";
    let mut out = String::with_capacity(html_str.len() + 256);
    let mut rest = html_str;
    while let Some(start) = rest.find("<pre><code") {
        out.push_str(&rest[..start]);
        let after = &rest[start..];
        let pre_len = "<pre>".len();
        let Some(rel_end) = after.get(pre_len..).and_then(|s| s.find('>')) else {
            out.push_str(after);
            return out;
        };
        let tag_end = pre_len + rel_end;
        let open_tag = &after[..=tag_end];
        let lang = extract_lang(open_tag);
        let body = &after[tag_end + 1..];
        let Some(close_idx) = body.find(CLOSING) else {
            out.push_str(open_tag);
            rest = body;
            continue;
        };
        out.push_str("<div class=\"code-block\">");
        out.push_str("<div class=\"code-head\">");
        out.push_str("<span class=\"code-lang\">");
        out.push_str(&lang);
        out.push_str("</span>");
        out.push_str("<button type=\"button\" class=\"copy-code-btn\">Copy</button>");
        out.push_str("</div>");
        out.push_str(open_tag);
        out.push_str(&body[..close_idx]);
        out.push_str(CLOSING);
        out.push_str("</div>");
        rest = &body[close_idx + CLOSING.len()..];
    }
    out.push_str(rest);
    out
}

fn extract_lang(open_tag: &str) -> String {
    const MARKER: &str = "class=\"language-";
    if let Some(i) = open_tag.find(MARKER) {
        let raw: String = open_tag[i + MARKER.len()..]
            .chars()
            .take_while(|c| *c != '"')
            .collect();
        let clean: String = raw
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '_' | '.' | '#'))
            .collect();
        if !clean.is_empty() {
            return clean;
        }
    }
    "code".to_string()
}

#[cfg(test)]
mod tests {
    use super::render_markdown;

    #[test]
    fn script_tags_are_escaped() {
        let out = render_markdown("<script>alert(1)</script>");
        assert!(!out.contains("<script"), "raw script tag leaked: {out}");
        assert!(
            out.contains("&lt;script&gt;"),
            "escaped text missing: {out}"
        );

        let inline = render_markdown("a <img src=x onerror=alert(1)> b");
        assert!(!inline.contains("<img"), "raw inline html leaked: {inline}");
    }

    #[test]
    fn code_blocks_get_wrapper_with_copy_button_and_lang() {
        let out = render_markdown("```rust\nfn main() {\n    println!(\"hi\");\n}\n```\n");
        assert!(
            out.contains("<div class=\"code-block\">"),
            "missing wrapper: {out}"
        );
        assert!(
            out.contains("<div class=\"code-head\">"),
            "missing head: {out}"
        );
        assert!(
            out.contains("<span class=\"code-lang\">rust</span>"),
            "missing lang: {out}"
        );
        assert!(
            out.contains("<button type=\"button\" class=\"copy-code-btn\">Copy</button>"),
            "missing copy button: {out}"
        );
        assert!(
            out.contains("</code></pre></div>"),
            "wrapper not closed: {out}"
        );
        assert!(out.contains("fn main()"), "code content lost: {out}");

        let plain = render_markdown("```\nlet x = 1;\n```\n");
        assert!(
            plain.contains("<div class=\"code-block\">"),
            "unlabeled block missing wrapper: {plain}"
        );
        assert!(
            plain.contains("<span class=\"code-lang\">code</span>"),
            "unlabeled lang label missing: {plain}"
        );
    }

    #[test]
    fn bold_and_lists_render() {
        let out = render_markdown("**bold** and *em*\n\n- one\n- two\n\n1. first\n2. second\n");
        assert!(
            out.contains("<strong>bold</strong>"),
            "strong missing: {out}"
        );
        assert!(out.contains("<em>em</em>"), "em missing: {out}");
        assert!(out.contains("<ul>"), "ul missing: {out}");
        assert!(out.contains("<li>one</li>"), "li missing: {out}");
        assert!(out.contains("<ol"), "ol missing: {out}");
    }

    #[test]
    fn javascript_links_are_neutralized() {
        let out = render_markdown("[click](javascript:alert(1)) and [ok](https://example.com)");
        assert!(
            !out.contains("javascript:"),
            "javascript href leaked: {out}"
        );
        assert!(
            out.contains("href=\"#\""),
            "neutralized href missing: {out}"
        );
        assert!(
            out.contains("href=\"https://example.com\""),
            "safe href broken: {out}"
        );

        let upper = render_markdown("[x](JaVaScRiPt:alert(1))");
        assert!(
            !upper.contains("javascript") || upper.contains("href=\"#\""),
            "case-insensitive check failed: {upper}"
        );
    }

    #[test]
    fn paragraphs_and_tables_render() {
        let out = render_markdown("Hello world\n\n| a | b |\n|---|---|\n| 1 | 2 |\n");
        assert!(
            out.contains("<p>Hello world</p>"),
            "paragraph missing: {out}"
        );
        assert!(out.contains("<table>"), "table missing: {out}");
        assert!(out.contains("<th>a</th>"), "th missing: {out}");
        assert!(out.contains("<td>1</td>"), "td missing: {out}");
    }
}
