//! uBlock Origin's list pre-parser, for Android Chromium.
//!
//! uBO's lists wrap rules for one platform in `!#if <condition>` ... `!#else` ... `!#endif` blocks, and
//! adblock-rust has no pre-parser of its own (0.13.6 reads these lines as comments and keeps every rule
//! between them). So a block for Firefox or for uBO Lite would be applied on a phone. This evaluates the
//! conditions the way uBO does on Chromium for Android and drops the lines whose condition is false.
//!
//! Conditions use `!`, `&&`, `||` and parentheses over uBO's tokens
//! (https://github.com/gorhill/uBlock/wiki/Static-filter-syntax#if-condition). An unknown token is false,
//! as uBO treats it. `!#include` lines are expanded before this runs (Kotlin on the phone, the CI script for
//! the APK's copies), so any left over are dropped like comments.

/// Tokens that are true for Maglev: uBO's syntax on Chromium, on a phone, with user stylesheets. HTML
/// filtering, IP address matching, Manifest V3, uBO Lite and every other browser are false.
const TRUE_TOKENS: &[&str] = &[
    "ext_ublock",
    "env_chromium",
    "env_mobile",
    "cap_user_stylesheet",
];

fn token_value(token: &str) -> bool {
    TRUE_TOKENS.contains(&token)
}

/// Evaluates one `!#if` condition. A condition that can't be read is false, so its block is dropped.
pub fn eval_condition(expr: &str) -> bool {
    // A hostile list can make this one line of megabytes, and each character would become a token.
    if expr.len() > MAX_LEN {
        return false;
    }
    let tokens = tokenize(expr);
    let mut p = Parser {
        tokens: &tokens,
        pos: 0,
        depth: 0,
    };
    match p.or() {
        Some(v) if p.pos == tokens.len() => v,
        _ => false,
    }
}

#[derive(Debug, PartialEq)]
enum Tok {
    Not,
    And,
    Or,
    Open,
    Close,
    Word(String),
}

fn tokenize(s: &str) -> Vec<Tok> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b' ' | b'\t' => i += 1,
            b'!' => {
                out.push(Tok::Not);
                i += 1;
            }
            b'(' => {
                out.push(Tok::Open);
                i += 1;
            }
            b')' => {
                out.push(Tok::Close);
                i += 1;
            }
            b'&' if b.get(i + 1) == Some(&b'&') => {
                out.push(Tok::And);
                i += 2;
            }
            b'|' if b.get(i + 1) == Some(&b'|') => {
                out.push(Tok::Or);
                i += 2;
            }
            c if c.is_ascii_alphanumeric() || c == b'_' => {
                let start = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1;
                }
                out.push(Tok::Word(s[start..i].to_string()));
            }
            // Anything else makes the condition unreadable.
            _ => {
                out.push(Tok::Word(String::new()));
                out.push(Tok::Close);
                return out;
            }
        }
    }
    out
}

/// The longest condition that is read. Real ones stay well under a hundred characters.
const MAX_LEN: usize = 4096;

/// How many `!` or `(` may nest: each level recurses, so a hostile list could overflow the stack and kill the app.
/// Real lists nest two or three.
const MAX_DEPTH: u32 = 32;

struct Parser<'a> {
    tokens: &'a [Tok],
    pos: usize,
    depth: u32,
}

impl Parser<'_> {
    fn or(&mut self) -> Option<bool> {
        let mut v = self.and()?;
        while self.tokens.get(self.pos) == Some(&Tok::Or) {
            self.pos += 1;
            let r = self.and()?;
            v = v || r;
        }
        Some(v)
    }

    fn and(&mut self) -> Option<bool> {
        let mut v = self.unary()?;
        while self.tokens.get(self.pos) == Some(&Tok::And) {
            self.pos += 1;
            let r = self.unary()?;
            v = v && r;
        }
        Some(v)
    }

    fn unary(&mut self) -> Option<bool> {
        // Too deep reads as unreadable, so the condition is false like any other it can't read.
        if self.depth >= MAX_DEPTH {
            return None;
        }
        self.depth += 1;
        let v = self.unary_inner();
        self.depth -= 1;
        v
    }

    fn unary_inner(&mut self) -> Option<bool> {
        match self.tokens.get(self.pos)? {
            Tok::Not => {
                self.pos += 1;
                Some(!self.unary()?)
            }
            Tok::Open => {
                self.pos += 1;
                let v = self.or()?;
                if self.tokens.get(self.pos) != Some(&Tok::Close) {
                    return None;
                }
                self.pos += 1;
                Some(v)
            }
            Tok::Word(w) => {
                self.pos += 1;
                if w.is_empty() {
                    None
                } else {
                    Some(token_value(w))
                }
            }
            _ => None,
        }
    }
}

/// The list text with every `!#if` block evaluated. Lines inside a false block are dropped; the
/// directive lines themselves are dropped too. A `!#else` flips the innermost block; an unmatched
/// `!#endif` is ignored, and a block left open runs to the end of the text, as in uBO.
pub fn preprocess(text: &str) -> String {
    if !text.contains("!#") {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    // Each open block: (its own condition after `!#else` flips, whether its parent is on).
    let mut stack: Vec<(bool, bool)> = Vec::new();
    let mut on = true;
    for line in text.lines() {
        let t = line.trim_start();
        if let Some(rest) = t.strip_prefix("!#if") {
            // `!#if` must be followed by a space; `!#iffy` is a comment.
            if rest.starts_with(' ') || rest.starts_with('\t') {
                let cond = eval_condition(rest.trim());
                stack.push((cond, on));
                on = on && cond;
                continue;
            }
        } else if t.starts_with("!#else") {
            if let Some(top) = stack.last_mut() {
                top.0 = !top.0;
                on = top.1 && top.0;
            }
            continue;
        } else if t.starts_with("!#endif") {
            if let Some((_, parent)) = stack.pop() {
                on = parent;
            }
            continue;
        } else if t.starts_with("!#include") {
            continue;
        }
        if on {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conditions_follow_android_chromium() {
        assert!(eval_condition("env_chromium"));
        assert!(eval_condition("env_mobile"));
        assert!(!eval_condition("env_firefox"));
        assert!(!eval_condition("cap_html_filtering"));
        assert!(!eval_condition("ext_ubol"));
        assert!(eval_condition("!ext_ubol"));
        assert!(eval_condition("env_chromium && !env_mv3"));
        assert!(eval_condition("env_firefox || env_chromium"));
        assert!(!eval_condition("(env_firefox || env_safari) && env_mobile"));
        assert!(eval_condition("!(env_firefox || env_safari) && env_mobile"));
        assert!(!eval_condition("false"));
        assert!(!eval_condition("adguard_app_android"));
        assert!(!eval_condition("unknown_token"));
    }

    #[test]
    fn unreadable_conditions_are_false() {
        assert!(!eval_condition(""));
        assert!(!eval_condition("env_chromium &&"));
        assert!(!eval_condition("(env_chromium"));
        assert!(!eval_condition("env_chromium env_mobile"));
        assert!(!eval_condition("env_chromium; drop"));
    }

    #[test]
    fn blocks_are_kept_or_dropped() {
        let text = "\
a
!#if env_firefox
firefox-only
!#else
not-firefox
!#endif
!#if env_mobile
mobile
!#if cap_html_filtering
html
!#endif
mobile-after
!#endif
b
!#include filters-2025.txt
";
        let out = preprocess(text);
        assert_eq!(out, "a\nnot-firefox\nmobile\nmobile-after\nb\n");
    }

    #[test]
    fn nested_false_parent_hides_true_child() {
        let text = "!#if env_firefox\n!#if env_mobile\nx\n!#endif\n!#else\ny\n!#endif\n";
        assert_eq!(preprocess(text), "y\n");
    }

    #[test]
    fn stray_directives_are_harmless() {
        assert_eq!(preprocess("!#endif\na\n!#else\nb\n"), "a\nb\n");
        assert_eq!(preprocess("!#if env_firefox\na\n"), "");
        assert_eq!(preprocess("!#iffy comment\na\n"), "!#iffy comment\na\n");
    }

    #[test]
    fn text_without_directives_is_unchanged() {
        let t = "||ads.example^\n! comment\n";
        assert_eq!(preprocess(t), t);
    }
}
