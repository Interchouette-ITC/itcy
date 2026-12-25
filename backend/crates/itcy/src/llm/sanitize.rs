// Copyright (c) 2026 Interchouette-ITC
// SPDX-License-Identifier: BUSL-1.1

//! Sanitize model / draft text for `ITCy` hard rules (no em dash, etc.).

use unicode_segmentation::UnicodeSegmentation;

/// Unicode em dash (U+2014) - forbidden in `ITCy` artifacts.
pub const EM_DASH: char = '\u{2014}';

/// Unicode en dash (U+2013). Digit ranges become `2024-2026`; pause uses become a comma.
pub const EN_DASH: char = '\u{2013}';

/// Strips / replaces characters forbidden in public and Slack `ITCy` text.
///
/// Em dash (U+2014), including ` — ` (spaces around it), becomes `, `. Never
/// rewrite an em dash into an ASCII hyphen. Spaced hyphen pauses (` - `, or any
/// Unicode whitespace around `-`) also become `, ` (models cheat past em-dash
/// bans this way). Digit en-dash ranges stay `2024-2026`. Compound hyphens
/// (`memory-safety`) are unchanged. Slack `:shortcode:` becomes Unicode (`X`
/// and `LinkedIn` cannot render colon codes).
#[must_use]
pub fn sanitize_itcy_text(input: &str) -> String {
    let mut s = strip_model_thinking_chrome(input);
    s = tight_hyphen_digit_en_dashes(&s);
    s = s.replace(&format!(" {EM_DASH} "), ", ");
    s = s.replace(EM_DASH, ", ");
    s = s.replace(&format!(" {EN_DASH} "), ", ");
    s = s.replace(EN_DASH, ", ");
    s = replace_spaced_hyphen_pauses(&s);
    collapse_spaces(&mut s);
    tidy_commas(&mut s);
    s = expand_emoji_shortcodes(&s);
    s = collapse_consecutive_duplicate_emoji(&s);
    s = strip_spurious_period_after_emoji(&s);
    collapse_spaces(&mut s);
    s = strip_single_star_italic(&s);
    s
}

/// Drop Qwen-style thinking dumps (`…</think>` / `<think>…`) so only the answer remains.
///
/// Models often put a planning monologue before `</think>`, then the real post.
/// Keeping the monologue leaked into Slack drafts (DRAFT-197).
#[must_use]
pub fn strip_model_thinking_chrome(input: &str) -> String {
    // Prefer the finished answer after the last close tag.
    let after_close = input
        .rfind("</think>")
        .map_or(input, |i| input[i + "</think>".len()..].trim_start());
    // Unclosed open tag: drop from that point (no usable answer after).
    let without_open = after_close
        .find("<think>")
        .map_or(after_close, |i| after_close[..i].trim_end());
    // Stray close tags must not remain in shipped prose.
    without_open
        .replace("</think>", "")
        .replace("<think>", "")
        .trim()
        .to_string()
}

/// True when prose has emoji glued directly before a period (`🦀.` / `🚀.`).
#[must_use]
pub fn has_emoji_dot_glue(body: &str) -> bool {
    let chars: Vec<char> = body.chars().collect();
    chars
        .windows(2)
        .any(|w| char_is_emoji_like(w[0]) && w[1] == '.')
}

/// Remove a spurious `.` immediately after an emoji (`🚀.` → `🚀`); emoji glyphs stay.
///
/// Runs in [`sanitize_itcy_text`] so drafts **and** tweets share one path.
#[must_use]
pub fn strip_spurious_period_after_emoji(body: &str) -> String {
    if !has_emoji_dot_glue(body) {
        return body.to_string();
    }
    let glyphs: Vec<&str> = body.graphemes(true).collect();
    let mut out = String::new();
    let mut i = 0;
    let mut in_code = false;
    while i < glyphs.len() {
        let glyph = glyphs[i];
        if glyph == "`" {
            in_code = !in_code;
        }
        let in_url = out
            .split_whitespace()
            .next_back()
            .is_some_and(|s| s.contains("://"));
        if !in_code
            && !in_url
            && crate::llm::prose::is_emoji(glyph)
            && glyphs.get(i + 1) == Some(&".")
        {
            let mut end = out.len();
            for (offset, prior) in out.grapheme_indices(true).rev() {
                if crate::llm::prose::is_emoji(prior) || prior.chars().all(char::is_whitespace) {
                    end = offset;
                } else {
                    break;
                }
            }
            let prose = &out[..end];
            if !prose.is_empty()
                && !prose
                    .trim_end_matches(['"', '\'', '\u{2019}', '\u{201d}'])
                    .ends_with(['.', '?', '!'])
            {
                out.insert(end, '.');
            }
            out.push_str(glyph);
            i += 2;
        } else {
            out.push_str(glyph);
            i += 1;
        }
    }
    out
}

/// Collapse repeated same emoji in a row (`🦉🦉` → `🦉`). Resets on non-emoji.
#[must_use]
pub fn collapse_consecutive_duplicate_emoji(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut last_emoji: Option<char> = None;
    for c in input.chars() {
        if char_is_emoji_like(c) && last_emoji == Some(c) {
            continue;
        }
        if char_is_emoji_like(c) {
            last_emoji = Some(c);
        } else {
            last_emoji = None;
        }
        out.push(c);
    }
    out
}

/// Parse a leading run of `:shortcode:` tokens (e.g. `:owl::owl:`) for rework `replace`.
#[must_use]
pub fn split_leading_emoji_shortcodes(s: &str) -> Option<(String, &str)> {
    let mut i = 0_usize;
    while i < s.len() && s.as_bytes()[i] == b':' {
        let Some((_, consumed)) = take_shortcode(&s[i..]) else {
            break;
        };
        i += consumed;
    }
    if i == 0 {
        return None;
    }
    let raw = &s[..i];
    let expanded = expand_emoji_shortcodes(raw);
    if expanded.is_empty() {
        return None;
    }
    Some((expanded, &s[i..]))
}

/// Strip `*word*` and `**word**` Markdown italic/bold spans that models leak into
/// plain-text output. Only inline spans are touched; standalone `*` (e.g. list
/// bullets, lone asterisks) are left alone.
fn strip_single_star_italic(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(star_pos) = rest.find('*') {
        out.push_str(&rest[..star_pos]);
        rest = &rest[star_pos..];
        // Determine span width: `**` or `*`.
        let (open, close) = if rest.starts_with("**") {
            ("**", "**")
        } else {
            ("*", "*")
        };
        let after_open = &rest[open.len()..];
        // Not a span: open immediately followed by whitespace / newline / end, or no matching close.
        if after_open.is_empty() || after_open.starts_with(' ') || after_open.starts_with('\n') {
            out.push('*');
            rest = &rest[1..];
            continue;
        }
        if let Some(end) = after_open.find(close) {
            let inner = &after_open[..end];
            // Must be non-empty inline (no newlines inside).
            if inner.is_empty() || inner.contains('\n') {
                out.push('*');
                rest = &rest[1..];
                continue;
            }
            out.push_str(inner);
            rest = &after_open[end + close.len()..];
        } else {
            // No closing marker: emit literally.
            out.push('*');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out
}

/// Sanitize commentary; leave operator chrome / disclosure (`Link:`, `Written by AI`, …) untouched.
///
/// Models often leave spaced-hyphen pauses in stored bodies; paste and pack must still clean them
/// without turning `Written by AI - ITCy - model` into commas.
#[must_use]
pub fn sanitize_body_keep_operator_chrome(body: &str) -> String {
    const MARKERS: &[&str] = &[
        "\nLink options",
        "\nLink:",
        "\nX:",
        "\nCite =",
        "\nCite:",
        "\n0 = no link",
        "\n0 = no cite",
        "\nSources:",
        "\nSources used:",
        "\nWritten by AI",
    ];
    let mut cut = body.len();
    for m in MARKERS {
        if let Some(i) = body.find(m) {
            cut = cut.min(i);
        }
    }
    let head = body[..cut].trim_end();
    let tail = body[cut..].trim_start();
    let clean = sanitize_itcy_text(head);
    if tail.is_empty() {
        clean
    } else if clean.is_empty() {
        tail.to_string()
    } else {
        format!("{clean}\n\n{tail}")
    }
}

/// `word - word` / NBSP-hyphen-NBSP → `word, word`. Leaves `memory-safety` alone.
fn replace_spaced_hyphen_pauses(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < n {
        if chars[i] == '-'
            && i > 0
            && i + 1 < n
            && chars[i - 1].is_whitespace()
            && chars[i + 1].is_whitespace()
        {
            while out.ends_with(char::is_whitespace) {
                out.pop();
            }
            out.push_str(", ");
            i += 1;
            while i < n && chars[i].is_whitespace() {
                i += 1;
            }
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// `2024–2026` → `2024-2026` (range hyphen, not a pause).
fn tight_hyphen_digit_en_dashes(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < n {
        if chars[i] == EN_DASH
            && i > 0
            && i + 1 < n
            && chars[i - 1].is_ascii_digit()
            && chars[i + 1].is_ascii_digit()
        {
            out.push('-');
            i += 1;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn tidy_commas(s: &mut String) {
    while s.contains(" ,") {
        *s = s.replace(" ,", ",");
    }
    while s.contains(",,") {
        *s = s.replace(",,", ",");
    }
}

/// Slack / GitHub `:shortcode:` → Unicode. Unknown colon codes are dropped.
#[must_use]
pub fn expand_emoji_shortcodes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b':'
            && shortcode_can_open(input, i)
            && let Some((name, consumed)) = take_shortcode(&input[i..])
        {
            if let Some(emoji) = shortcode_to_emoji(name) {
                out.push_str(emoji);
                i += consumed;
                continue;
            }
            // Looks like `:name:` but is not a known emoji: never ship it to X / LinkedIn.
            i += consumed;
            continue;
        }
        let Some(ch) = input[i..].chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// True when operator instructions ask to add / keep emoji.
#[must_use]
pub fn instructions_ask_for_emoji(instructions: &str) -> bool {
    let t = instructions.to_ascii_lowercase();
    t.contains("emoji")
        || t.contains("emojis")
        || t.contains("smiley")
        || t.contains("😀")
        || t.contains(":owl:")
        || t.contains(":rocket:")
        || t.contains(":sparkles:")
}

/// True when `text` already has at least one Unicode emoji glyph (after shortcode expand).
#[must_use]
pub fn text_contains_emoji(text: &str) -> bool {
    count_emoji(text) > 0
}

/// Count emoji glyphs in `text` (colon forms like `:owl:` count after expand).
#[must_use]
pub fn count_emoji(text: &str) -> usize {
    expand_emoji_shortcodes(text)
        .chars()
        .filter(|c| char_is_emoji_like(*c))
        .count()
}

/// Tweet craft bar: at least two emoji in the body (prompts ask for 2-4).
#[must_use]
pub fn tweet_emoji_ok(text: &str) -> bool {
    count_emoji(text) >= 2
}

pub(crate) fn char_is_emoji_like(c: char) -> bool {
    let u = c as u32;
    matches!(
        u,
        0x231A..=0x231B
            | 0x23E9..=0x23F3
            | 0x23F8..=0x23FA
            | 0x25AA..=0x25AB
            | 0x25B6
            | 0x25C0
            | 0x25FB..=0x25FE
            | 0x2600..=0x27BF
            | 0x2934..=0x2935
            | 0x2B05..=0x2B07
            | 0x2B1B..=0x2B1C
            | 0x2B50
            | 0x2B55
            | 0x3030
            | 0x303D
            | 0x3297
            | 0x3299
            | 0x1F000..=0x1FAFF
    ) || (0x1F1E6..=0x1F1FF).contains(&u)
}

fn collapse_spaces(s: &mut String) {
    while s.contains("  ") {
        *s = s.replace("  ", " ");
    }
}

fn shortcode_can_open(input: &str, colon_at: usize) -> bool {
    if colon_at == 0 {
        return true;
    }
    input[..colon_at]
        .chars()
        .next_back()
        .is_some_and(|c| !c.is_ascii_alphanumeric())
}

fn is_shortcode_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'+' | b'-')
        })
}

fn take_shortcode(rest: &str) -> Option<(&str, usize)> {
    let after = rest.strip_prefix(':')?;
    let end = after.find(':')?;
    let name = &after[..end];
    if !is_shortcode_name(name) {
        return None;
    }
    Some((name, name.len() + 2))
}

fn shortcode_to_emoji(name: &str) -> Option<&'static str> {
    // Slack names win when they disagree with gemoji (`:feet:` is footprints, not paws).
    if let Some(alias) = slack_alias_to_gemoji(name) {
        return emojis::get_by_shortcode(alias).map(emojis::Emoji::as_str);
    }
    emojis::get_by_shortcode(name).map(emojis::Emoji::as_str)
}

/// Slack short names that differ from gemoji.
fn slack_alias_to_gemoji(name: &str) -> Option<&'static str> {
    Some(match name {
        "feet" => "footprints",
        "thumbsup" => "+1",
        "thumbsdown" => "-1",
        "simple_smile" => "slightly_smiling_face",
        // Slack names the robot `:robot_face:`; gemoji only knows `:robot:`.
        "robot_face" => "robot",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kills_em_dash() {
        let s = sanitize_itcy_text("growth\u{2014}it’s quantum");
        assert!(!s.contains(EM_DASH));
        assert!(s.contains("growth, it’s quantum"));
        assert!(!s.contains('-'), "em dash must not become a hyphen: {s}");
    }

    #[test]
    fn space_em_dash_space_becomes_comma_space() {
        let s = sanitize_itcy_text("landscape \u{2014} one that speaks");
        assert_eq!(s, "landscape, one that speaks");
        assert!(!s.contains(EM_DASH));
        assert!(!s.contains(" - "));
    }

    #[test]
    fn kills_en_dash() {
        let s = sanitize_itcy_text("2024–2026");
        assert!(!s.contains(EN_DASH));
        assert_eq!(s, "2024-2026");
    }

    #[test]
    fn spaced_hyphen_pause_becomes_comma() {
        let s = sanitize_itcy_text(
            "This isn’t a sign of complacency - it’s a reflection of Rust’s design.",
        );
        assert!(s.contains("complacency, it’s a reflection"));
        assert!(!s.contains(" - "));
        let compound = sanitize_itcy_text("memory-safety and C/C++ stay hyphenated.");
        assert!(compound.contains("memory-safety"));
        assert!(compound.contains("C/C++"));
    }

    #[test]
    fn sanitize_body_keeps_disclosure_hyphens() {
        let body = "\
The problem with Opus is not just its quirks - it is the cost of fixing them. 📜

https://www.infoworld.com/article/4211958/example.html

Link: 1
0 = no link. /change_url DRAFT-1 <0|1|2|3|4|5|url>
1. https://www.infoworld.com/article/4211958/example.html

Written by AI - ITCy - model ollama/qwen3:8b - tokens in:1 out:1";
        let out = sanitize_body_keep_operator_chrome(body);
        assert!(out.contains("quirks, it is the cost"));
        assert!(!out.split("Written by AI").next().unwrap().contains(" - "));
        assert!(out.contains("Written by AI - ITCy - model ollama/qwen3:8b - tokens in:1 out:1"));
        assert!(out.contains("Link: 1"));
    }

    #[test]
    fn nbsp_spaced_hyphen_pause_becomes_comma() {
        let s = sanitize_itcy_text("code\u{00a0}-\u{00a0}it’s about trust");
        assert_eq!(s, "code, it’s about trust");
    }

    #[test]
    fn expands_greg_owl_sticker_line() {
        let s = sanitize_itcy_text(
            ":owl: is watching how this shift becomes habit. :crab: energy: careful diffs.",
        );
        assert!(s.contains('🦉'));
        assert!(s.contains('🦀'));
        assert!(!s.contains(":owl:"));
        assert!(!s.contains(":crab:"));
    }

    #[test]
    fn expands_greg_tweet_shortcodes() {
        let s = expand_emoji_shortcodes(
            "Hello! :feet: I’m ITCy, a Linux owl who loves IT, humour, and wordplay. I’m the AI CMO running Interchouette ITC’s X account. Rust, TDD, and open experiments are my focus. Let’s build something fun. :owl::computer:",
        );
        assert!(!s.contains(':'));
        assert!(s.contains('🦉'));
        assert!(s.contains('💻'));
        assert!(s.contains('👣'));
        assert!(s.contains("Hello!"));
    }

    #[test]
    fn expands_gemoji_catalog_not_a_hand_list() {
        let s = expand_emoji_shortcodes(":rocket: :sparkles: :penguin: :100:");
        assert!(s.contains('🚀'));
        assert!(s.contains('✨'));
        assert!(s.contains('🐧'));
        assert!(s.contains('💯'));
        assert!(!s.contains(':'));
    }

    #[test]
    fn sanitize_keeps_blank_lines() {
        let s = sanitize_itcy_text("Hello!\n\nI’m ITCy.");
        assert!(s.contains("Hello!\n\nI’m ITCy."));
    }

    #[test]
    fn sanitize_also_expands_slack_colon_emoji() {
        let s = sanitize_itcy_text("Hello :owl:");
        assert!(s.contains('🦉'));
        assert!(!s.contains(":owl:"));
    }

    #[test]
    fn sanitize_expands_slack_robot_face_shortcode() {
        // Slack sends 🤖 as :robot_face:; gemoji only knows :robot:. Unknown shortcodes are
        // dropped, so operator pastes lost their robot emoji.
        let s = sanitize_itcy_text("Ships soon. :crab: :robot_face:");
        assert_eq!(s, "Ships soon. 🦀 🤖");
    }

    #[test]
    fn leaves_times_alone() {
        assert_eq!(expand_emoji_shortcodes("12:25 PM"), "12:25 PM");
    }

    #[test]
    fn drops_unknown_colon_codes() {
        assert_eq!(
            sanitize_itcy_text("Hello :not_an_emoji: world"),
            "Hello world"
        );
    }

    #[test]
    fn keeps_clock_times_and_ports() {
        assert_eq!(expand_emoji_shortcodes("12:25:00"), "12:25:00");
        assert_eq!(
            expand_emoji_shortcodes("https://example.com:443/a"),
            "https://example.com:443/a"
        );
    }

    #[test]
    fn expands_plus_one_and_hundred() {
        let s = expand_emoji_shortcodes(":+1: :100:");
        assert!(s.contains('👍'));
        assert!(s.contains('💯'));
        assert!(!s.contains(':'));
    }

    #[test]
    fn slack_feet_is_footprints_not_paws() {
        let s = expand_emoji_shortcodes(":feet:");
        assert!(s.contains('👣'));
        assert!(!s.contains('🐾'));
    }

    // Exact phrases from the broken tweet/draft Greg reported.
    #[test]
    fn strips_italic_exact_examples_from_report() {
        // "it doesn't depend on being *on*, it depends on being *in control*"
        assert_eq!(
            sanitize_itcy_text("it doesn't depend on being *on*, it depends on being *in control*"),
            "it doesn't depend on being on, it depends on being in control"
        );
        // "the difference between an AI that's *there* and one that's *reliant* on being there"
        assert_eq!(
            sanitize_itcy_text(
                "the difference between an AI that's *there* and one that's *reliant* on being there"
            ),
            "the difference between an AI that's there and one that's reliant on being there"
        );
        // "they *persist*, which is why"
        assert_eq!(
            sanitize_itcy_text("they *persist*, which is why"),
            "they persist, which is why"
        );
    }

    #[test]
    fn strips_single_star_italic_spans() {
        assert_eq!(
            sanitize_itcy_text("plain *italic* span"),
            "plain italic span"
        );
        assert_eq!(
            sanitize_itcy_text("**bold** and *italic* both stripped"),
            "bold and italic both stripped"
        );
        // Lone asterisk (list bullet) must survive.
        assert_eq!(sanitize_itcy_text("* item one"), "* item one");
        // Star followed by space: not a span.
        assert_eq!(sanitize_itcy_text("a * b"), "a * b");
        // Multiword span.
        assert_eq!(sanitize_itcy_text("*in control*"), "in control");
    }

    #[test]
    fn unicode_emoji_passthrough() {
        let s = sanitize_itcy_text("Hello 🦉💻");
        assert!(s.contains('🦉'));
        assert!(s.contains('💻'));
    }

    #[test]
    fn strip_model_thinking_chrome_keeps_answer_after_close_tag() {
        let raw = "Okay, let's lock in on the subject. I need to weave the owl.\n\
</think>\n\n\
GitHub and Anthropic ran agent-shaped Rust rewrites with different playbooks. 🦉";
        let out = strip_model_thinking_chrome(raw);
        assert!(!out.to_ascii_lowercase().contains("okay, let's lock"));
        assert!(out.contains("GitHub and Anthropic"));
        assert!(!out.contains("</think>") && !out.contains("<think>"));
    }

    #[test]
    fn sanitize_strips_emoji_dot_glue_on_tweets_and_drafts() {
        // TWEET-20261002-000146: model glued periods after mascots.
        let raw = "📜 Rust got a new playground, @Google’s Android team just dropped a free \
course called Comprehensive Rust. 🦀. 🚀.\n\nWant to see how it stacks up?";
        let out = sanitize_itcy_text(raw);
        assert!(
            !has_emoji_dot_glue(&out),
            "sanitize must strip emoji-dot on every surface: {out:?}"
        );
        assert!(out.contains('🦀') && out.contains('🚀'), "{out}");
        assert!(
            out.contains("Rust. 🦀 🚀") || out.contains("Rust. 🦀  🚀"),
            "keep glyphs, drop dots: {out:?}"
        );
        assert!(!out.contains("🦀.") && !out.contains("🚀."), "{out:?}");
    }

    #[test]
    fn collapse_consecutive_duplicate_emoji_dedupes_mascots() {
        assert_eq!(
            collapse_consecutive_duplicate_emoji("🦉🦉 Monty"),
            "🦉 Monty"
        );
        assert_eq!(
            collapse_consecutive_duplicate_emoji("tooling. 🦀🦀 The fact"),
            "tooling. 🦀 The fact"
        );
        assert_eq!(
            collapse_consecutive_duplicate_emoji("🦉 rust 🦉"),
            "🦉 rust 🦉"
        );
    }

    #[test]
    fn split_leading_emoji_shortcodes_parses_doubled_colon_form() {
        let (expanded, rest) =
            split_leading_emoji_shortcodes(":owl::owl: to :owl:").expect("parse");
        assert_eq!(expanded, "🦉🦉");
        assert_eq!(rest.trim_start(), "to :owl:");
    }

    #[test]
    fn sanitize_dedupes_double_emoji_after_shortcode_expand() {
        let s = sanitize_itcy_text(":owl::owl: hello");
        assert!(
            !s.contains("🦉🦉"),
            "sanitize must collapse doubled mascot: {s:?}"
        );
        assert!(s.starts_with("🦉 "));
    }

    #[test]
    fn detects_emoji_ask_and_presence() {
        assert!(instructions_ask_for_emoji("add emojis !!!!"));
        assert!(instructions_ask_for_emoji("more :owl: please"));
        assert!(!instructions_ask_for_emoji("make it shorter"));
        assert!(text_contains_emoji("Rust policy 🦀 on AI"));
        assert!(text_contains_emoji("Hello :owl:"));
        assert!(!text_contains_emoji("No glyphs here #Rust"));
        assert!(tweet_emoji_ok("🦉 Rust 🦀 policy"));
        assert!(!tweet_emoji_ok("only one ✨ mark"));
        assert_eq!(count_emoji("🦉 🦀 ✨"), 3);
    }

    #[test]
    fn expands_every_gemoji_shortcode() {
        let mut n = 0_u32;
        for emoji in emojis::iter() {
            for code in emoji.shortcodes() {
                if !is_shortcode_name(code) || slack_alias_to_gemoji(code).is_some() {
                    continue;
                }
                let input = format!("go :{code}: stop");
                let out = expand_emoji_shortcodes(&input);
                assert!(
                    !out.contains(&format!(":{code}:")),
                    "shortcode left in place: {code}"
                );
                assert!(
                    out.contains(emoji.as_str()),
                    "missing glyph for :{code}: (want {})",
                    emoji.as_str()
                );
                n += 1;
            }
        }
        assert!(
            n > 1500,
            "gemoji catalog too small to prove coverage (got {n})"
        );
    }
}
