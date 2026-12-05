use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{borrow::Cow, fmt::Write};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Cue {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct AssStyle {
    pub width: u32,
    pub height: u32,
    pub font_name: String,
    pub font_size: u32,
    pub margin_v: u32,
    pub foreground: [u8; 3],
    pub outline_color: [u8; 3],
    pub outline_px: f32,
    pub shadow_px: f32,
    pub bold: bool,
    pub wrap_style: u8,
    pub margin_h: u32,
    pub secondary_color: [u8; 3],
    pub shadow_alpha: u8,
}

impl AssStyle {
    pub fn landscape() -> Self {
        Self {
            width: 1920,
            height: 1080,
            font_name: "sans-serif".into(),
            font_size: 52,
            margin_v: 46,
            foreground: [255, 255, 255],
            outline_color: [0, 0, 0],
            outline_px: 3.0,
            shadow_px: 1.0,
            bold: false,
            wrap_style: 0,
            margin_h: 80,
            secondary_color: [255, 255, 255],
            shadow_alpha: 128,
        }
    }

    pub fn portrait() -> Self {
        Self {
            width: 1080,
            height: 1920,
            font_size: 60,
            margin_v: 160,
            margin_h: 45,
            ..Self::landscape()
        }
    }

    pub fn upstream_horizontal() -> Self {
        Self {
            width: 384,
            height: 288,
            font_name: "Arial".into(),
            font_size: 14,
            margin_v: 20,
            foreground: [255, 191, 0],
            outline_color: [0, 0, 0],
            outline_px: 2.5,
            shadow_px: 1.5,
            bold: true,
            wrap_style: 2,
            margin_h: 10,
            secondary_color: [255, 0, 0],
            shadow_alpha: 100,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Srt,
    Vtt,
}

pub fn parse(text: &str) -> Result<Vec<Cue>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let text = normalize_newlines(text);
    let mut lines = text.lines().peekable();
    while lines.peek().is_some_and(|line| line.trim().is_empty()) {
        lines.next();
    }

    let format = if lines.peek().is_some_and(|line| has_marker(line, "WEBVTT")) {
        lines
            .by_ref()
            .take_while(|line| !line.trim().is_empty())
            .for_each(drop);
        Format::Vtt
    } else {
        Format::Srt
    };

    let mut cues = Vec::new();
    let mut cue_index = 0;
    while let Some(first) = lines.by_ref().find(|line| !line.trim().is_empty()) {
        let mut block = lines.by_ref().take_while(|line| !line.trim().is_empty());
        if format == Format::Vtt
            && (has_marker(first, "NOTE") || matches!(first.trim_end(), "STYLE" | "REGION"))
        {
            block.for_each(drop);
            continue;
        }

        cue_index += 1;
        let timing = if first.contains("-->") {
            first
        } else {
            block
                .next()
                .with_context(|| format!("cue {cue_index} is missing a timing line"))?
        };
        let (start_ms, end_ms) = parse_interval(timing, format)
            .with_context(|| format!("invalid timing in cue {cue_index}"))?;
        let mut text = String::new();
        for line in block {
            if !text.is_empty() {
                text.push('\n');
            }
            append_plain_text(&mut text, line, format);
        }
        // Auto-caption files may include a timed gap with no displayed text.
        if text.trim().is_empty() {
            continue;
        }
        let cue = Cue {
            start_ms,
            end_ms,
            text,
        };
        validate_cue(&cue).with_context(|| format!("invalid subtitle cue {cue_index}"))?;
        cues.push(cue);
    }
    ensure!(!cues.is_empty(), "subtitle file contains no cues");
    Ok(cues)
}

pub fn render_srt(cues: &[Cue]) -> Result<String> {
    render(cues, Format::Srt)
}

pub fn render_vtt(cues: &[Cue]) -> Result<String> {
    render(cues, Format::Vtt)
}

pub fn bilingual(source: &[Cue], translated: &[Cue]) -> Result<Vec<Cue>> {
    validate_bilingual(source, translated)?;
    Ok(source
        .iter()
        .zip(translated)
        .map(|(source, translated)| Cue {
            start_ms: source.start_ms,
            end_ms: source.end_ms,
            text: format!("{}\n{}", translated.text, source.text),
        })
        .collect())
}

pub fn short_form(cues: &[Cue]) -> Result<Vec<Cue>> {
    ensure!(!cues.is_empty(), "there are no subtitle cues to shorten");
    let mut result = Vec::new();
    for (index, cue) in cues.iter().enumerate() {
        validate_cue(cue).with_context(|| format!("invalid subtitle cue {}", index + 1))?;
        let lines = portrait_lines(&cue.text);
        let parts = lines.len();
        if parts as u64 > cue.end_ms - cue.start_ms {
            result.push(cue.clone());
            continue;
        }
        result.extend(lines.into_iter().enumerate().map(|(index, text)| {
            let (start_ms, end_ms) = portion(cue, index, parts);
            Cue {
                start_ms,
                end_ms,
                text,
            }
        }));
    }
    result.sort_by_key(|cue| cue.start_ms);
    Ok(result)
}

pub fn short_bilingual(source: &[Cue], translated: &[Cue]) -> Result<Vec<Cue>> {
    validate_bilingual(source, translated)?;
    let mut result = Vec::new();
    for (source, target) in source.iter().zip(translated) {
        let source_lines = portrait_lines(&source.text);
        let target_lines = portrait_lines(&target.text);
        let parts = source_lines.len().max(target_lines.len());
        if parts as u64 > source.end_ms - source.start_ms {
            result.push(Cue {
                start_ms: source.start_ms,
                end_ms: source.end_ms,
                text: format!("{}\n{}", target.text, source.text),
            });
            continue;
        }
        // Retain the shorter track while the corresponding longer track advances.
        for index in 0..parts {
            let (start_ms, end_ms) = portion(source, index, parts);
            let top = &target_lines[index * target_lines.len() / parts];
            let bottom = &source_lines[index * source_lines.len() / parts];
            result.push(Cue {
                start_ms,
                end_ms,
                text: format!("{top}\n{bottom}"),
            });
        }
    }
    result.sort_by_key(|cue| cue.start_ms);
    Ok(result)
}

fn validate_bilingual(source: &[Cue], translated: &[Cue]) -> Result<()> {
    ensure!(!source.is_empty(), "there are no subtitle cues to combine");
    ensure!(
        source.len() == translated.len(),
        "source and translation have different cue counts"
    );
    for (index, (source, translated)) in source.iter().zip(translated).enumerate() {
        let number = index + 1;
        validate_cue(source).with_context(|| format!("invalid source cue {number}"))?;
        validate_cue(translated).with_context(|| format!("invalid translated cue {number}"))?;
        ensure!(
            (source.start_ms, source.end_ms) == (translated.start_ms, translated.end_ms),
            "source and translation have different timing for cue {number}"
        );
    }
    Ok(())
}

fn portrait_lines(text: &str) -> Vec<String> {
    const MAX_COLUMNS: usize = 20;
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut remaining = normalized.as_str();
    let mut lines = Vec::new();
    while !remaining.is_empty() {
        let mut end = remaining.len();
        let mut columns = 0;
        let mut last_space = None;
        for (offset, grapheme) in remaining.grapheme_indices(true) {
            if grapheme == " " {
                last_space = Some(offset);
            }
            columns += grapheme.width();
            if offset > 0 && columns > MAX_COLUMNS {
                end = last_space.unwrap_or(offset);
                break;
            }
        }
        lines.push(remaining[..end].trim_end().to_owned());
        remaining = remaining[end..].trim_start();
    }
    lines
}

fn portion(cue: &Cue, index: usize, total: usize) -> (u64, u64) {
    // Caption inputs have segment boundaries. Interior boundaries are estimates.
    let duration = u128::from(cue.end_ms - cue.start_ms);
    let at = |index: usize| cue.start_ms + (duration * index as u128 / total as u128) as u64;
    (at(index), at(index + 1))
}

pub fn render_ass(cues: &[Cue], style: &AssStyle) -> Result<String> {
    ensure!(!cues.is_empty(), "there are no subtitle cues to export");
    ensure!(
        style.width > 0 && style.height > 0,
        "ASS resolution must be nonzero"
    );
    ensure!(
        style.font_size > 0 && style.font_size < style.height,
        "invalid ASS font size"
    );
    ensure!(style.margin_v < style.height, "invalid ASS bottom margin");
    ensure!(
        !style.font_name.trim().is_empty()
            && !style.font_name.contains(',')
            && !style.font_name.chars().any(char::is_control),
        "invalid ASS font name"
    );

    ensure!(
        style.margin_h < style.width.div_ceil(2),
        "invalid ASS side margin"
    );
    ensure!(style.wrap_style <= 3, "invalid ASS wrap style");
    ensure!(
        style.outline_px.is_finite()
            && style.outline_px >= 0.0
            && style.shadow_px.is_finite()
            && style.shadow_px >= 0.0,
        "invalid ASS outline or shadow size"
    );
    let mut output = format!(
        concat!(
            "[Script Info]\nScriptType: v4.00+\nPlayResX: {}\nPlayResY: {}\n",
            "WrapStyle: {}\nScaledBorderAndShadow: yes\n\n",
            "[V4+ Styles]\n",
            "Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n",
            "Style: Default,{},{},{},{},{},&H{:02X}000000,{},0,0,0,100,100,0,0,1,{},{},2,{},{},{},1\n\n",
            "[Events]\n",
            "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n",
        ),
        style.width,
        style.height,
        style.wrap_style,
        style.font_name.trim(),
        style.font_size,
        ass_color(style.foreground),
        ass_color(style.secondary_color),
        ass_color(style.outline_color),
        style.shadow_alpha,
        if style.bold { -1 } else { 0 },
        style.outline_px,
        style.shadow_px,
        style.margin_h,
        style.margin_h,
        style.margin_v,
    );
    for (index, cue) in cues.iter().enumerate() {
        validate_cue(cue).with_context(|| format!("invalid subtitle cue {}", index + 1))?;
        let start = ass_centiseconds(cue.start_ms);
        let end = ass_centiseconds(cue.end_ms).max(start + 1);
        output.push_str("Dialogue: 0,");
        append_ass_timestamp(&mut output, start);
        output.push(',');
        append_ass_timestamp(&mut output, end);
        output.push_str(",Default,,0,0,0,,");
        append_ass_text(&mut output, &cue.text);
        output.push('\n');
    }
    Ok(output)
}

fn ass_color([red, green, blue]: [u8; 3]) -> String {
    format!("&H00{blue:02X}{green:02X}{red:02X}")
}

fn ass_centiseconds(milliseconds: u64) -> u64 {
    milliseconds / 10 + u64::from(milliseconds % 10 >= 5)
}

fn append_ass_timestamp(output: &mut String, centiseconds: u64) {
    let hours = centiseconds / 360_000;
    let minutes = centiseconds / 6000 % 60;
    let seconds = centiseconds / 100 % 60;
    let fraction = centiseconds % 100;
    write!(output, "{hours}:{minutes:02}:{seconds:02}.{fraction:02}")
        .expect("writing to a String cannot fail");
}

fn append_ass_text(output: &mut String, text: &str) {
    let mut lines = text
        .split(['\r', '\n'])
        .filter(|line| !line.trim().is_empty());
    if let Some(first) = lines.next() {
        append_ass_line(output, first);
    }
    for line in lines {
        output.push_str("\\N");
        append_ass_line(output, line);
    }
}

fn append_ass_line(output: &mut String, line: &str) {
    for character in line.chars() {
        match character {
            // ASS treats unescaped braces as drawing or styling commands.
            '{' => output.push('｛'),
            '}' => output.push('｝'),
            '\\' => output.push_str("\\\u{2060}"),
            '\t' => output.push(' '),
            control if control.is_control() => (),
            other => output.push(other),
        }
    }
}

fn render(cues: &[Cue], format: Format) -> Result<String> {
    ensure!(!cues.is_empty(), "there are no subtitle cues to export");
    let mut output = String::new();
    if format == Format::Vtt {
        output.push_str("WEBVTT\n\n");
    }

    for (index, cue) in cues.iter().enumerate() {
        validate_cue(cue).with_context(|| format!("invalid subtitle cue {}", index + 1))?;
        if format == Format::Srt {
            writeln!(output, "{}", index + 1).expect("writing to a String cannot fail");
        }
        append_timestamp(&mut output, cue.start_ms, format);
        output.push_str(" --> ");
        append_timestamp(&mut output, cue.end_ms, format);
        output.push('\n');

        // Blank payload lines would close the cue in both formats.
        for line in cue
            .text
            .split(['\r', '\n'])
            .filter(|line| !line.trim().is_empty())
        {
            if format == Format::Srt {
                // Some SRT readers recognize timing lines even without an intervening blank line.
                let mut fragments = line.split("-->");
                output.push_str(fragments.next().unwrap_or_default());
                for fragment in fragments {
                    output.push_str("--\u{2060}>");
                    output.push_str(fragment);
                }
            } else {
                append_escaped_vtt(&mut output, line);
            }
            output.push('\n');
        }
        output.push('\n');
    }
    Ok(output)
}

fn normalize_newlines(text: &str) -> Cow<'_, str> {
    if text
        .match_indices('\r')
        .any(|(offset, _)| text.as_bytes().get(offset + 1) != Some(&b'\n'))
    {
        Cow::Owned(text.replace("\r\n", "\n").replace('\r', "\n"))
    } else {
        Cow::Borrowed(text)
    }
}

fn has_marker(line: &str, marker: &str) -> bool {
    line.strip_prefix(marker)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '\t']))
}

fn validate_cue(cue: &Cue) -> Result<()> {
    ensure!(cue.start_ms < cue.end_ms, "end must come after start");
    ensure!(!cue.text.trim().is_empty(), "cue text is empty");
    ensure!(!cue.text.contains('\0'), "cue text contains a null byte");
    Ok(())
}

fn parse_interval(line: &str, format: Format) -> Result<(u64, u64)> {
    let (start, end_and_settings) = line.split_once("-->").context("missing --> separator")?;
    let end = end_and_settings
        .split_ascii_whitespace()
        .next()
        .context("missing end timestamp")?;
    let start_ms = parse_timestamp(start.trim(), format).context("invalid start timestamp")?;
    let end_ms = parse_timestamp(end, format).context("invalid end timestamp")?;
    ensure!(start_ms < end_ms, "end must come after start");
    Ok((start_ms, end_ms))
}

fn parse_timestamp(value: &str, format: Format) -> Option<u64> {
    let (clock, milliseconds) = match format {
        Format::Srt => value.split_once([',', '.'])?,
        Format::Vtt => value.split_once('.')?,
    };
    let mut clock = clock.rsplit(':');
    let seconds = parse_digits(clock.next()?, 2)?;
    let minutes = parse_digits(clock.next()?, 2)?;
    let hours: u64 = match clock.next() {
        Some(hours) if hours.len() >= 2 && hours.bytes().all(|byte| byte.is_ascii_digit()) => {
            hours.parse().ok()?
        }
        None if format == Format::Vtt => 0,
        _ => return None,
    };
    if clock.next().is_some() || seconds >= 60 || minutes >= 60 {
        return None;
    }
    hours
        .checked_mul(3_600_000)?
        .checked_add(minutes * 60_000 + seconds * 1_000 + parse_digits(milliseconds, 3)?)
}

fn parse_digits(value: &str, length: usize) -> Option<u64> {
    if value.len() != length || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

fn append_timestamp(output: &mut String, milliseconds: u64, format: Format) {
    let hours = milliseconds / 3_600_000;
    let minutes = milliseconds / 60_000 % 60;
    let seconds = milliseconds / 1_000 % 60;
    let fraction = milliseconds % 1_000;
    let separator = if format == Format::Srt { ',' } else { '.' };
    write!(
        output,
        "{hours:02}:{minutes:02}:{seconds:02}{separator}{fraction:03}"
    )
    .expect("writing to a String cannot fail");
}

fn append_escaped_vtt(output: &mut String, line: &str) {
    let mut start = 0;
    for (index, character) in line.match_indices(['&', '<', '>']) {
        output.push_str(&line[start..index]);
        output.push_str(match character {
            "&" => "&amp;",
            "<" => "&lt;",
            ">" => "&gt;",
            _ => unreachable!("only the requested characters are matched"),
        });
        start = index + 1;
    }
    output.push_str(&line[start..]);
}

fn append_plain_text(output: &mut String, line: &str, format: Format) {
    for fragment in line.split_inclusive('>') {
        let plain = fragment
            .strip_suffix('>')
            .and_then(|fragment| fragment.rsplit_once('<'))
            .filter(|(_, tag)| is_caption_tag(tag, format))
            .map_or(fragment, |(plain, _)| plain);
        if format == Format::Vtt {
            append_vtt_entities(output, plain);
        } else {
            output.push_str(plain);
        }
    }
}

fn is_caption_tag(tag: &str, format: Format) -> bool {
    let tag = tag.strip_prefix('/').unwrap_or(tag);
    let name = tag
        .split(|character: char| character.is_ascii_whitespace() || character == '.')
        .next()
        .unwrap_or_default();
    match format {
        Format::Srt => ["b", "i", "u", "font"]
            .iter()
            .any(|known| name.eq_ignore_ascii_case(known)),
        Format::Vtt => {
            matches!(name, "b" | "i" | "u" | "c" | "v" | "lang" | "ruby" | "rt")
                || parse_timestamp(tag, format).is_some()
        }
    }
}

fn append_vtt_entities(output: &mut String, text: &str) {
    let mut fragments = text.split('&');
    output.push_str(fragments.next().unwrap_or_default());
    for fragment in fragments {
        let entity = fragment
            .as_bytes()
            .iter()
            .take(6)
            .position(|&byte| byte == b';')
            .map(|end| (&fragment[..end], &fragment[end + 1..]));
        let character = entity.and_then(|(name, rest)| {
            let decoded = match name {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "lrm" => '\u{200e}',
                "rlm" => '\u{200f}',
                "nbsp" => '\u{00a0}',
                _ => return None,
            };
            Some((decoded, rest))
        });
        if let Some((decoded, rest)) = character {
            output.push(decoded);
            output.push_str(rest);
        } else {
            output.push('&');
            output.push_str(fragment);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_srt_bom_newlines_overlaps_and_long_durations() -> Result<()> {
        let cues = parse(concat!(
            "\u{feff}1\r\n125:00:00,001 --> 125:00:05,200\r\n",
            "<i>Tiếng Việt</i>\r\n日本語\r\n\r\n",
            "2\r125:00:03,050 --> 125:00:05,200\rhello\r\r",
            "3\n125:00:03,050 --> 125:00:05,200\nagain",
        ))?;
        assert_eq!(cues.len(), 3);
        assert_eq!(cues[0].start_ms, 450_000_001);
        assert_eq!(cues[0].text, "Tiếng Việt\n日本語");
        assert_eq!(cues[1].start_ms, cues[2].start_ms);
        assert_eq!(parse(&render_srt(&cues)?)?, cues);
        assert_eq!(parse(&render_vtt(&cues)?)?, cues);
        Ok(())
    }

    #[test]
    fn parses_vtt_metadata_cue_settings_and_common_markup() -> Result<()> {
        let cues = parse(concat!(
            "WEBVTT subtitles\nKind: captions\nLanguage: en\n\n",
            "NOTE A multiline comment\nwith more detail\n\n",
            "STYLE\n::cue { color: white }\n\n",
            "REGION\nid:main\n\n",
            "00:00.500 --> 00:01.500\n \n\n",
            "some-cue\n00:01.500 --> 00:03.499 align:start position:20%\n",
            "<v Kim><c.green>Hello</c> &amp; <00:02.000>xin chào! &lt;b&gt;\n",
        ))?;
        assert_eq!(
            cues,
            vec![Cue {
                start_ms: 1_500,
                end_ms: 3_499,
                text: "Hello & xin chào! <b>".into(),
            }]
        );
        assert_eq!(parse(&render_vtt(&cues)?)?, cues);
        Ok(())
    }

    #[test]
    fn rejects_missing_reversed_equal_and_overflowing_timings() {
        for timing in [
            "00:00:02,000",
            "00:00:02,000 --> 00:00:01,000",
            "00:00:02,000 --> 00:00:02,000",
            "00:00:02,000 --> 00:00:02,0010",
            "00:60:00,000 --> 00:60:01,000",
            "00:00:00,000 --> 99999999999999999:00:00,000",
        ] {
            assert!(parse(&format!("1\n{timing}\ntest")).is_err(), "{timing}");
        }
    }

    #[test]
    fn cue_text_cannot_create_additional_cues_during_export() -> Result<()> {
        let cues = [Cue {
            start_ms: 200,
            end_ms: 5_400,
            text: "Test\n\n2\n00:00:00,300 --> 00:00:01,400\n<script> & test".into(),
        }];
        let srt = render_srt(&cues)?;
        assert_eq!(srt.matches("-->").count(), 1);
        assert_eq!(parse(&srt)?.len(), 1);
        let vtt = render_vtt(&cues)?;
        assert!(vtt.contains("&lt;script&gt; &amp; test"));
        assert_eq!(vtt.matches("-->").count(), 1);
        assert_eq!(parse(&vtt)?[0].text, cues[0].text.replace("\n\n", "\n"));
        Ok(())
    }

    #[test]
    fn pairs_target_then_source_at_identical_times() -> Result<()> {
        let source = parse("1\n00:00:01,001 --> 00:00:04,002\nHello\nworld")?;
        let mut target = parse("1\n00:00:01,001 --> 00:00:04,002\nXin chào thế giới")?;
        let paired = bilingual(&source, &target)?;
        assert_eq!(paired[0].text, "Xin chào thế giới\nHello\nworld");
        assert_eq!((paired[0].start_ms, paired[0].end_ms), (1_001, 4_002));
        target[0].end_ms += 1;
        assert!(bilingual(&source, &target).is_err());
        assert!(short_bilingual(&source, &target).is_err());
        Ok(())
    }

    #[test]
    fn short_cues_keep_graphemes_and_original_timing_bounds() -> Result<()> {
        let prefix = "一".repeat(9);
        let family = "👨‍👩‍👧‍👦";
        let accent = "e\u{301}";
        let text = format!("{prefix}{family}{accent} Việt Nam");
        let source = vec![Cue {
            start_ms: 1_000,
            end_ms: 4_501,
            text,
        }];
        let short = short_form(&source)?;
        assert_eq!(short[0].text, format!("{prefix}{family}"));
        assert_eq!(short[1].text, format!("{accent} Việt Nam"));
        assert_eq!(short[0].start_ms, source[0].start_ms);
        assert_eq!(short[0].end_ms, short[1].start_ms);
        assert_eq!(short[1].end_ms, source[0].end_ms);
        let target = vec![Cue {
            text: "Translation".into(),
            ..source[0].clone()
        }];
        let paired = short_bilingual(&source, &target)?;
        assert_eq!(paired[0].text, format!("Translation\n{prefix}{family}"));
        assert_eq!(paired[1].text, format!("Translation\n{accent} Việt Nam"));
        Ok(())
    }

    #[test]
    fn ass_preserves_line_breaks_without_injecting_overrides() -> Result<()> {
        let cues = [Cue {
            start_ms: 1_001,
            end_ms: 1_002,
            text: "Việt Nam\n{\\p1}\\N".into(),
        }];
        let mut style = AssStyle::portrait();
        style.foreground = [255, 64, 16];
        let ass = render_ass(&cues, &style)?;
        assert!(ass.contains("PlayResX: 1080\nPlayResY: 1920"));
        assert!(ass.contains("&H001040FF"));
        assert!(ass.contains("Dialogue: 0,0:00:01.00,0:00:01.01,Default,"));
        assert!(ass.contains("Việt Nam\\N｛\\\u{2060}p1｝\\\u{2060}N"));
        style.font_name = "x\nDialogue: injected".into();
        assert!(render_ass(&cues, &style).is_err());
        Ok(())
    }

    #[test]
    fn upstream_horizontal_matches_the_major_ass_style() -> Result<()> {
        let cues = parse("1\n00:00:00,500 --> 00:00:04,000\nOpenCreator subtitle fixture")?;
        let ass = render_ass(&cues, &AssStyle::upstream_horizontal())?;
        assert!(ass.contains("PlayResX: 384\nPlayResY: 288\nWrapStyle: 2"));
        assert!(ass.contains(concat!(
            "Style: Default,Arial,14,&H0000BFFF,&H000000FF,&H00000000,&H64000000,",
            "-1,0,0,0,100,100,0,0,1,2.5,1.5,2,10,10,20,1\n"
        )));
        Ok(())
    }
}
