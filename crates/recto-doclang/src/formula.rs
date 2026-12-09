//! Safe LaTeX → Typst math conversion via `mitex`, with length caps and graceful fallback.

use crate::limits::Limits;

/// Converted math expression ready for Typst emission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConvertedFormula {
    /// Typst math body (without surrounding `$...$`), or `None` if conversion failed.
    pub typst_math: Option<String>,
    /// Extracted `\tag{...}` label (e.g., `(1)`), if present on a display equation.
    pub tag: Option<String>,
    /// Cleaned original LaTeX string for fallback rendering.
    pub raw_fallback: String,
}

/// Converts a LaTeX formula string into Typst math syntax safely.
pub fn convert_latex(raw: &str, limits: &Limits) -> ConvertedFormula {
    let trimmed = raw.trim();
    let fallback = trimmed.to_owned();
    if trimmed.is_empty() || trimmed.len() > limits.max_formula_bytes {
        return ConvertedFormula {
            typst_math: None,
            tag: None,
            raw_fallback: fallback,
        };
    }

    // Strip optional outer $...$, $$...$$, \[...\], \(...\) delimiters that models sometimes emit.
    let inner = strip_outer_delims(trimmed);
    let (body, tag) = extract_trailing_tag(inner);

    // Unwrap `\begin{aligned}...\end{aligned}` / `align*` into clean Typst alignment lines
    // so `mitex` emits native `&` / `\` math alignment without needing custom macros.
    let cleaned = unwrap_aligned_env(body);

    // Block LaTeX directives that pass raw Typst code (`\iftypst` in mitex) or attempt file I/O.
    if contains_forbidden_latex(&cleaned) {
        return ConvertedFormula {
            typst_math: None,
            tag,
            raw_fallback: fallback,
        };
    }

    // `mitex::convert_math` can panic on some malformed LaTeX (e.g. bare `\label` or `\includegraphics`);
    // catch any panic so untrusted formulas degrade cleanly to literal fallback (Rule 6).
    let converted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| mitex::convert_math(&cleaned, None)))
        .ok()
        .and_then(Result::ok);

    match converted {
        Some(converted) => {
            let post = sanitize_mitex_output(&converted);
            if post.trim().is_empty() {
                ConvertedFormula {
                    typst_math: None,
                    tag,
                    raw_fallback: fallback,
                }
            } else {
                ConvertedFormula {
                    typst_math: Some(post),
                    tag,
                    raw_fallback: fallback,
                }
            }
        }
        None => ConvertedFormula {
            typst_math: None,
            tag,
            raw_fallback: fallback,
        },
    }
}

fn contains_forbidden_latex(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    ["\\iftypst", "\\includegraphics", "\\input", "\\include", "\\write", "\\openin", "\\openout"]
        .iter()
        .any(|pat| lower.contains(pat))
}

fn strip_outer_delims(s: &str) -> &str {
    let s = s.trim();
    if let Some(rest) = s.strip_prefix("$$").and_then(|r| r.strip_suffix("$$")) {
        return rest.trim();
    }
    if let Some(rest) = s.strip_prefix("\\[").and_then(|r| r.strip_suffix("\\]")) {
        return rest.trim();
    }
    if let Some(rest) = s.strip_prefix("\\(").and_then(|r| r.strip_suffix("\\)")) {
        return rest.trim();
    }
    if s.len() >= 2 && s.starts_with('$') && s.ends_with('$') && !s[1..s.len() - 1].contains('$') {
        return s[1..s.len() - 1].trim();
    }
    s
}

/// Extracts a trailing `\tag{...}` from a display equation.
fn extract_trailing_tag(s: &str) -> (&str, Option<String>) {
    let trimmed = s.trim_end();
    if let Some(idx) = trimmed.rfind("\\tag{") {
        let after = &trimmed[idx + 5..];
        if let Some(end) = after.find('}')
            && after[end + 1..].trim().is_empty()
        {
            let tag_text = after[..end].trim();
            if !tag_text.is_empty() && tag_text.len() <= 32 {
                return (trimmed[..idx].trim_end(), Some(tag_text.to_owned()));
            }
        }
    }
    (trimmed, None)
}

fn unwrap_aligned_env(s: &str) -> String {
    let mut out = s.trim().to_owned();
    for env in ["aligned", "align*", "align", "gathered", "gather*", "split"] {
        let open = format!("\\begin{{{env}}}");
        let close = format!("\\end{{{env}}}");
        if let Some(rest) = out.strip_prefix(&open).and_then(|r| r.strip_suffix(&close)) {
            out = rest.trim().to_owned();
            break;
        }
    }
    out
}

/// Keeps `mitex` output strictly inside Typst math mode (Rule 6):
/// - Rejects any unescaped `$` (which would break out of `$ ... $` into the enclosing Typst code block).
/// - Rejects any code-mode `#func(...)`, `#_ident`, `#{...}`, `#(...)`, or `# <expr>`.
/// - Allows only content-bracketed text/style helpers (`#textmath[...]`, `#textrm[...]`, etc.)
///   with balanced brackets and no nested `#` or `$`.
fn sanitize_mitex_output(s: &str) -> String {
    const ALLOWED_HASH_PREFIXES: &[&str] = &["#textmath[", "#textrm[", "#textbf[", "#textit[", "#texttt[", "#text[", "#strong[", "#emph["];
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let escaped = i > 0 && bytes[i - 1] == b'\\' && {
            let mut slashes = 0usize;
            let mut k = i;
            while k > 0 && bytes[k - 1] == b'\\' {
                slashes += 1;
                k -= 1;
            }
            slashes % 2 == 1
        };
        if bytes[i] == b'$' && !escaped {
            return String::new();
        }
        if bytes[i] == b'#' && !escaped {
            let rest = &s[i..];
            let Some(prefix) = ALLOWED_HASH_PREFIXES.iter().find(|p| rest.starts_with(**p)) else {
                return String::new();
            };
            // Verify balanced `[...]` content block with no nested unescaped `#` or `$`.
            let mut j = i + prefix.len();
            let mut depth = 1usize;
            while j < bytes.len() && depth > 0 {
                if bytes[j] == b'\\' && j + 1 < bytes.len() {
                    j += 2;
                    continue;
                }
                match bytes[j] {
                    b'[' => depth += 1,
                    b']' => depth -= 1,
                    b'#' | b'$' => return String::new(),
                    _ => {}
                }
                j += 1;
            }
            if depth != 0 {
                return String::new();
            }
            i = j;
            continue;
        }
        i += 1;
    }
    s.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_aligned_and_text_math() {
        let lim = Limits::default();
        let f1 = r"\begin{aligned}z&=W_{2}\cdot GELU(W_{1}\cdot LN(mean(\sum\alpha_{i}h_{i})))\\p(\text{fine}\mid H)&=\sigma(z)\geq0.40\end{aligned}\tag{1}";
        let r1 = convert_latex(f1, &lim);
        assert!(r1.typst_math.is_some());
        assert_eq!(r1.tag.as_deref(), Some("1"));
    }
}
