//! Heuristics that mark translated subtitle cues worth a second look.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::{provider::GlossaryTerm, subtitle::Cue};

const MAX_CHARACTERS_PER_SECOND: u64 = 20;
const MAX_LINES: usize = 2;
const MAX_COLUMNS: usize = 42;

#[derive(Clone, Copy, PartialEq)]
enum Script {
    Latin,
    Cyrillic,
    Arabic,
    Thai,
    Kana,
    Han,
    Hangul,
}

fn script(character: char) -> Option<Script> {
    Some(match character as u32 {
        0x41..=0x5A | 0x61..=0x7A | 0xC0..=0x24F | 0x1E00..=0x1EFF => Script::Latin,
        0x400..=0x52F => Script::Cyrillic,
        0x600..=0x6FF | 0x750..=0x77F => Script::Arabic,
        0xE00..=0xE7F => Script::Thai,
        0x3041..=0x3096 | 0x30A1..=0x30FA | 0x31F0..=0x31FF | 0xFF66..=0xFF9D => Script::Kana,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x323AF => Script::Han,
        0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF => Script::Hangul,
        _ => return None,
    })
}

/// True when the translation is mostly written in one script but still carries
/// letters of another script that came from the source text.
fn leftover_script(source: &str, translated: &str) -> bool {
    let mut counts = [0usize; 7];
    for found in translated.chars().filter_map(script) {
        counts[found as usize] += 1;
    }
    let dominant = (0..counts.len()).max_by_key(|index| counts[*index]);
    let in_source = |wanted| {
        source
            .chars()
            .filter_map(script)
            .any(|found| found == wanted)
    };
    translated.chars().filter_map(script).any(|found| {
        Some(found as usize) != dominant
            && found != Script::Latin
            // Japanese mixes kanji into kana text.
            && !(found == Script::Han && dominant == Some(Script::Kana as usize))
            && in_source(found)
    })
}

/// Lists what looks wrong with one translated cue:
/// `empty`, `same` (identical to the source), `script` (source-script letters
/// left in the translation), `fast` (over 20 characters per second), `long`
/// (over two 42-column lines), `dup` (repeats the previous translation for a
/// different source) and `term` (a glossary rendering is missing).
pub fn flags(
    source: &Cue,
    translated: &Cue,
    previous: Option<(&Cue, &Cue)>,
    glossary: &[GlossaryTerm],
) -> Vec<&'static str> {
    let (original, text) = (source.text.trim(), translated.text.trim());
    if text.is_empty() {
        return vec!["empty"];
    }
    let mut flags = Vec::new();
    if text == original && text.chars().any(char::is_alphabetic) {
        flags.push("same");
    }
    if leftover_script(original, text) {
        flags.push("script");
    }
    let characters = text
        .graphemes(true)
        .filter(|grapheme| !grapheme.chars().all(char::is_whitespace))
        .count() as u64;
    let duration_ms = translated.end_ms.saturating_sub(translated.start_ms);
    if characters * 1000 > MAX_CHARACTERS_PER_SECOND * duration_ms {
        flags.push("fast");
    }
    let rows: usize = text
        .lines()
        .map(|line| line.width().div_ceil(MAX_COLUMNS).max(1))
        .sum();
    if rows > MAX_LINES {
        flags.push("long");
    }
    if previous.is_some_and(|(before, repeated)| {
        repeated.text.trim() == text && before.text.trim() != original
    }) {
        flags.push("dup");
    }
    let (original, text) = (original.to_lowercase(), text.to_lowercase());
    if glossary.iter().any(|term| {
        original.contains(&term.source().to_lowercase())
            && !text.contains(&term.target().to_lowercase())
    }) {
        flags.push("term");
    }
    flags
}

/// Flags every cue pair of two aligned tracks.
pub fn flag_tracks(
    source: &[Cue],
    translated: &[Cue],
    glossary: &[GlossaryTerm],
) -> Vec<Vec<&'static str>> {
    (0..source.len().min(translated.len()))
        .map(|index| {
            let previous = index
                .checked_sub(1)
                .map(|before| (&source[before], &translated[before]));
            flags(&source[index], &translated[index], previous, glossary)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::parse_glossary;

    fn cue(duration_ms: u64, text: &str) -> Cue {
        Cue {
            start_ms: 1000,
            end_ms: 1000 + duration_ms,
            text: text.into(),
        }
    }

    fn check(source: &str, translated: &str) -> Vec<&'static str> {
        flags(&cue(9000, source), &cue(9000, translated), None, &[])
    }

    #[test]
    fn accepts_a_clean_translation() {
        assert!(
            check(
                "锦衣卫是皇帝的亲军。",
                "Cẩm Y Vệ là thân quân của hoàng đế."
            )
            .is_empty()
        );
        assert!(check("1949", "1949").is_empty());
        assert!(check("我用 iPhone。", "Tôi dùng iPhone.").is_empty());
    }

    #[test]
    fn flags_empty_and_untranslated_text() {
        assert_eq!(check("你好。", " \n"), ["empty"]);
        assert_eq!(check("你好。", "你好。"), ["same"]);
        assert_eq!(check("Hello there.", "Hello there."), ["same"]);
    }

    #[test]
    fn flags_leftover_source_script() {
        assert_eq!(check("青龙来了。", "青龙 đã đến."), ["script"]);
        assert_eq!(
            check("ありがとう、田中さん。", "Cảm ơn, 田中さん."),
            ["script"]
        );
        assert_eq!(check("안녕하세요.", "Xin chào 안녕."), ["script"]);
        assert_eq!(check("Привет, мир.", "Hello, мир."), ["script"]);
        // Kanji inside a Japanese translation of Chinese is expected.
        assert!(check("青龙来了。", "青龍がやって来ました。").is_empty());
        // Kana left in a Chinese translation of Japanese is not.
        assert_eq!(check("青龍が来た。", "青龙が来了。"), ["script"]);
    }

    #[test]
    fn flags_reading_speed_by_grapheme() {
        let text = "Một hai ba bốn năm sáu bảy tám chín mười";
        let characters = text.graphemes(true).filter(|part| *part != " ").count() as u64;
        assert_eq!(characters, 31);
        let source = cue(1500, "一二三四五六七八九十");
        assert_eq!(flags(&source, &cue(1500, text), None, &[]), ["fast"]);
        assert!(flags(&source, &cue(1550, text), None, &[]).is_empty());
        // Decomposed Vietnamese counts one grapheme per letter.
        let decomposed = cue(1000, "a\u{0302}\u{0301}".repeat(20).as_str());
        assert!(flags(&source, &decomposed, None, &[]).is_empty());
    }

    #[test]
    fn flags_text_beyond_two_lines_of_42_columns() {
        let line = "a".repeat(42);
        assert!(check("长句。", &format!("{line}\n{line}")).is_empty());
        assert!(check("长句。", &"a".repeat(84)).is_empty());
        assert_eq!(check("长句。", &"a".repeat(85)), ["long"]);
        assert_eq!(check("长句。", &format!("{line}a\nb")), ["long"]);
        assert_eq!(check("长句。", "một\nhai\nba"), ["long"]);
        // Wide characters take two columns each.
        assert_eq!(check("long", &"长".repeat(43)), ["long"]);
    }

    #[test]
    fn flags_a_repeated_translation_of_a_different_source() {
        let previous = (cue(4000, "他走了。"), cue(4000, "Anh ấy đi rồi."));
        let repeated = cue(4000, "Anh ấy đi rồi.");
        let before = Some((&previous.0, &previous.1));
        assert_eq!(
            flags(&cue(4000, "他来了。"), &repeated, before, &[]),
            ["dup"]
        );
        assert!(flags(&cue(4000, "他走了。"), &repeated, before, &[]).is_empty());
    }

    #[test]
    fn flags_a_missing_glossary_rendering() {
        let glossary = parse_glossary("青龙 = Thanh Long\nNASA = NASA").unwrap();
        let term = |source: &str, translated: &str| {
            flags(&cue(4000, source), &cue(4000, translated), None, &glossary)
        };
        assert_eq!(term("青龙来了。", "Rồng Xanh đã đến."), ["term"]);
        assert!(term("青龙来了。", "THANH LONG đã đến.").is_empty());
        assert!(term("他来了。", "Anh ấy đã đến.").is_empty());
        assert_eq!(term("nasa 说", "Cơ quan vũ trụ nói"), ["term"]);
    }

    #[test]
    fn flags_tracks_with_the_previous_cue() {
        let source = [cue(4000, "他走了。"), cue(4000, "他来了。")];
        let translated = [cue(4000, "Anh ấy đi rồi."), cue(4000, "Anh ấy đi rồi.")];
        let flagged = flag_tracks(&source, &translated, &[]);
        assert_eq!(flagged, [vec![], vec!["dup"]]);
    }
}
