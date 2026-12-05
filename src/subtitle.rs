use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{borrow::Cow, fmt::Write};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Cue {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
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
}
