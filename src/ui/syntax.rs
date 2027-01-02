use crate::ui::theme::Theme;
use ratatui::style::Color as TuiColor;
use ratatui::text::{Line, Span};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::LazyLock;
use syntect::easy::HighlightLines;
use syntect::highlighting::HighlightState;
use syntect::parsing::ParseState;

// Simple FIFO cache (bounded) for highlighted blocks
// key = (lang_norm, hash)

fn hash_code(lang: &str, code: &str, theme_sig: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    lang.hash(&mut hasher);
    code.hash(&mut hasher);
    theme_sig.hash(&mut hasher);
    hasher.finish()
}

struct Checkpoint {
    key: (String, u64),
    theme: String,
    source: String,
    completed: usize,
    state: (HighlightState, ParseState),
}

struct SimpleCache {
    latest: Option<Checkpoint>,
    map: HashMap<(String, u64), Vec<Line<'static>>>,
    order: VecDeque<(String, u64)>,
    cap: usize,
}

impl SimpleCache {
    fn new(cap: usize) -> Self {
        Self {
            latest: None,
            map: HashMap::new(),
            order: VecDeque::new(),
            cap,
        }
    }
    fn resume(
        &mut self,
        lang: &str,
        theme: &str,
        code: &str,
    ) -> Option<(Checkpoint, Vec<Line<'static>>)> {
        let last = self.latest.as_ref()?;
        if last.key.0 != lang || last.theme != theme || !code.starts_with(&last.source) {
            return None;
        }
        let last = self.latest.take()?;
        let mut lines = self.map.remove(&last.key)?;
        self.order.retain(|key| key != &last.key);
        lines.truncate(last.completed);
        Some((last, lines))
    }
    fn put(&mut self, k: (String, u64), v: Vec<Line<'static>>) {
        if !self.map.contains_key(&k) {
            self.order.push_back(k.clone());
        }
        self.map.insert(k, v);
        while self.map.len() > self.cap {
            if let Some(old) = self.order.pop_front() {
                self.map.remove(&old);
            } else {
                break;
            }
        }
    }
}

thread_local! {
    // Syntect's Oniguruma parser state is bound to the rendering thread.
    static SYNTAX_CACHE: RefCell<SimpleCache> = RefCell::new(SimpleCache::new(64));
}

fn is_dark_background(c: &TuiColor) -> bool {
    match c {
        TuiColor::Rgb(r, g, b) => {
            let br = 0.2126 * (*r as f32) + 0.7152 * (*g as f32) + 0.0722 * (*b as f32);
            br < 128.0
        }
        TuiColor::Black => true,
        TuiColor::White => false,
        TuiColor::Gray | TuiColor::DarkGray => true,
        _ => true,
    }
}

fn normalize_lang_hint(s: &str) -> String {
    let t = s.trim().to_ascii_lowercase();
    match t.as_str() {
        "py" | "python" => "python".into(),
        "bash" | "sh" | "zsh" | "shell" => "bash".into(),
        "js" | "javascript" | "jsx" => "javascript".into(),
        "ts" | "tsx" | "typescript" => "typescript".into(),
        "json" => "json".into(),
        "toml" => "toml".into(),
        "yaml" | "yml" => "yaml".into(),
        "rust" | "rs" => "rust".into(),
        "go" => "go".into(),
        "c" | "h" => "c".into(),
        "cpp" | "cc" | "cxx" | "hpp" | "hxx" => "cpp".into(),
        "java" => "java".into(),
        "kotlin" | "kt" => "kotlin".into(),
        "swift" => "swift".into(),
        "html" => "html".into(),
        "css" => "css".into(),
        "sql" => "sql".into(),
        other => other.into(),
    }
}

fn parse_tui_color_from_syntect(c: syntect::highlighting::Color) -> TuiColor {
    let rgb = TuiColor::Rgb(c.r, c.g, c.b);
    // Quantize syntax colors to terminal depth so code blocks match theme rendering
    let depth = crate::utils::color::detect_color_depth();
    crate::utils::color::quantize_color(rgb, depth)
}

// Helper to choose a syntect theme name based on background brightness.
// Kept small and pure for testing.
pub(crate) fn pick_syntect_theme_name_for_theme(theme: &Theme) -> &'static str {
    if is_dark_background(&theme.background_color) {
        "base16-ocean.dark"
    } else {
        "InspiredGitHub"
    }
}

// Helper to build the cache-relevant theme signature.
pub(crate) fn build_theme_signature(theme: &Theme, chosen_syntect: &str) -> String {
    fn color_sig_opt(c: Option<TuiColor>) -> String {
        match c {
            Some(TuiColor::Rgb(r, g, b)) => format!("#{:02x}{:02x}{:02x}", r, g, b),
            Some(other) => format!("{:?}", other),
            None => "none".to_string(),
        }
    }
    format!(
        "{}|{}|{:?}",
        chosen_syntect,
        color_sig_opt(theme.md_codeblock_bg_color()),
        theme.background_color
    )
}

pub fn highlight_code_block(
    lang_hint: &str,
    code: &str,
    theme: &Theme,
) -> Option<Vec<Line<'static>>> {
    SYNTAX_CACHE.with_borrow_mut(|cache| highlight_cached(lang_hint, code, theme, cache))
}

fn highlight_cached(
    lang_hint: &str,
    code: &str,
    theme: &Theme,
    cache: &mut SimpleCache,
) -> Option<Vec<Line<'static>>> {
    let lang_norm = normalize_lang_hint(lang_hint);

    // Initialize syntect lazily
    static SYNTAX_SET: LazyLock<syntect::parsing::SyntaxSet> =
        LazyLock::new(syntect::parsing::SyntaxSet::load_defaults_newlines);
    static THEME_SET: LazyLock<syntect::highlighting::ThemeSet> =
        LazyLock::new(syntect::highlighting::ThemeSet::load_defaults);
    let ps = &*SYNTAX_SET;
    let ts = &*THEME_SET;

    // Pick a syntect theme that matches background brightness (higher contrast on light)
    let theme_name = pick_syntect_theme_name_for_theme(theme);
    let fallback_names = [
        "base16-ocean.light",
        "Solarized (light)",
        "base16-ocean.dark",
    ];
    let mut syn_theme = ts.themes.get(theme_name);
    if syn_theme.is_none() {
        for name in &fallback_names {
            if let Some(th) = ts.themes.get(*name) {
                syn_theme = Some(th);
                break;
            }
        }
    }
    let syn_theme = syn_theme?;

    // Build a theme signature so cache respects theme changes
    let theme_sig = build_theme_signature(theme, theme_name);
    let key = (lang_norm.clone(), hash_code(&lang_norm, code, &theme_sig));
    if let Some(lines) = cache.map.get(&key) {
        return Some(lines.clone());
    }
    let resume = cache.resume(&lang_norm, &theme_sig, code);

    // Find syntax
    let syntax = ps
        .find_syntax_by_token(&lang_norm)
        .unwrap_or_else(|| ps.find_syntax_plain_text());

    let (mut h, mut out, offset) = if let Some((last, lines)) = resume {
        let offset = last.source.rfind('\n').map_or(0, |i| i + 1);
        (
            HighlightLines::from_state(syn_theme, last.state.0, last.state.1),
            lines,
            offset,
        )
    } else {
        (HighlightLines::new(syntax, syn_theme), Vec::new(), 0)
    };
    let bg = theme.md_codeblock_bg_color();
    let render = |h: &mut HighlightLines<'_>, line: &str| {
        let ranges = h.highlight_line(line, ps).ok()?;
        let mut spans: Vec<Span<'static>> = Vec::new();
        for (style, text) in ranges {
            let frag = text.strip_suffix('\n').unwrap_or(text);
            if frag.is_empty() {
                continue;
            }
            let mut st =
                ratatui::style::Style::default().fg(parse_tui_color_from_syntect(style.foreground));
            if let Some(bgcol) = bg {
                st = st.bg(bgcol);
            }
            if let Some(last) = spans.last_mut().filter(|span| span.style == st) {
                last.content.to_mut().push_str(frag);
            } else {
                spans.push(Span::styled(frag.to_owned(), st));
            }
        }
        Some(if spans.is_empty() {
            Line::from("")
        } else {
            Line::from(spans)
        })
    };

    // The final unterminated line may tokenize differently when more text arrives.
    let end = code.rfind('\n').map_or(0, |i| i + 1);
    for line in syntect::util::LinesWithEndings::from(&code[offset..end]) {
        out.push(render(&mut h, line)?);
    }
    let checkpoint = Checkpoint {
        key: key.clone(),
        theme: theme_sig,
        source: code.to_owned(),
        completed: out.len(),
        state: h.state(),
    };
    if end < code.len() {
        let (highlight, parse) = checkpoint.state.clone();
        let mut tail = HighlightLines::from_state(syn_theme, highlight, parse);
        out.push(render(&mut tail, &code[end..])?);
    }

    let rendered = out.clone();
    cache.put(key, out);
    cache.latest = Some(checkpoint);
    Some(rendered)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Color;

    #[test]
    fn highlighted_lines_keep_text_and_merge_equal_styles() {
        let code = "fn main() {\n\n    let café = Some(42); // ☕\n}";
        for theme in [Theme::dark_default(), Theme::light()] {
            let lines = highlight_code_block("rust", code, &theme).unwrap();
            assert_eq!(lines.len(), code.lines().count());
            for (line, source) in lines.iter().zip(code.lines()) {
                assert_eq!(line.to_string(), source);
                assert!(line
                    .spans
                    .windows(2)
                    .all(|pair| pair[0].style != pair[1].style));
            }
            assert!(lines[2].spans.len() > 1);
        }
    }

    #[test]
    fn streaming_matches_fresh_highlighting_and_reuses_completed_lines() {
        let theme = Theme::dark_default();
        let mut cache = SimpleCache::new(64);
        let mut code = String::new();
        let mut first = None;
        for chunk in [
            "fn main() {\n    /*",
            " comment\n",
            "still a comment */\nlet s = \"abc",
            "\ndef\";\n",
            "}",
        ] {
            code.push_str(chunk);
            let actual = highlight_cached("rust", &code, &theme, &mut cache).unwrap();
            let expected =
                highlight_cached("rust", &code, &theme, &mut SimpleCache::new(64)).unwrap();
            assert_eq!(actual, expected);
            assert_eq!(cache.map.len(), 1);
            assert_eq!(cache.order.len(), 1);
            let spans = cache.map[&cache.order[0]][0].spans.as_ptr();
            assert_eq!(*first.get_or_insert(spans), spans);
        }
    }

    #[test]
    fn edits_language_and_theme_changes_restart_highlighting() {
        let dark = Theme::dark_default();
        let light = Theme::light();
        let mut cache = SimpleCache::new(64);
        for (lang, code, theme) in [
            ("rust", "/*\nabc", &dark),
            ("rust", "fn f() {}\nabc", &dark),
            ("python", "fn f() {}\nabcdef", &dark),
            ("python", "fn f() {}\nabcdefg", &light),
        ] {
            let actual = highlight_cached(lang, code, theme, &mut cache).unwrap();
            let expected = highlight_cached(lang, code, theme, &mut SimpleCache::new(64)).unwrap();
            assert_eq!(actual, expected);
        }
        assert_eq!(cache.map.len(), 4);
    }

    #[test]
    fn normalize_lang_hint_maps_common_aliases() {
        assert_eq!(normalize_lang_hint("py"), "python");
        assert_eq!(normalize_lang_hint("JS"), "javascript");
        assert_eq!(normalize_lang_hint("TsX"), "typescript");
        assert_eq!(normalize_lang_hint("yml"), "yaml");
        assert_eq!(normalize_lang_hint("hpp"), "cpp");
        assert_eq!(normalize_lang_hint("rs"), "rust");
    }

    #[test]
    fn dark_background_heuristic_basic() {
        assert!(is_dark_background(&Color::Black));
        assert!(!is_dark_background(&Color::White));
        assert!(is_dark_background(&Color::Rgb(10, 10, 10)));
        assert!(!is_dark_background(&Color::Rgb(240, 240, 240)));
    }

    #[test]
    fn theme_selection_matches_brightness() {
        let mut dark = crate::ui::theme::Theme::dark_default();
        dark.background_color = Color::Rgb(10, 10, 10);
        let mut light = crate::ui::theme::Theme::light();
        light.background_color = Color::Rgb(245, 245, 245);
        assert_eq!(
            pick_syntect_theme_name_for_theme(&dark),
            "base16-ocean.dark"
        );
        assert_eq!(pick_syntect_theme_name_for_theme(&light), "InspiredGitHub");
    }

    #[test]
    fn theme_signature_changes_with_theme() {
        let mut dark = crate::ui::theme::Theme::dark_default();
        dark.background_color = Color::Rgb(10, 10, 10);
        let mut light = crate::ui::theme::Theme::light();
        light.background_color = Color::Rgb(245, 245, 245);
        // Also vary codeblock bg to ensure it’s captured
        dark.md_codeblock_bg = Some(Color::Rgb(30, 30, 30));
        light.md_codeblock_bg = Some(Color::Rgb(230, 230, 230));

        let s1 = build_theme_signature(&dark, pick_syntect_theme_name_for_theme(&dark));
        let s2 = build_theme_signature(&light, pick_syntect_theme_name_for_theme(&light));
        assert_ne!(s1, s2);
    }
}
