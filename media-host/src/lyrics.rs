//! Timed lyrics: from the player itself, from an `.lrc` file beside the music, or, when allowed,
//! from an online library.

use std::{
    collections::VecDeque,
    env,
    io::Read,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::Duration,
};

use anyhow::{Result, bail};
use media_protocol::{LyricLine, PlayerSnapshot, framing::MAX_JSON_BYTES};
use percent_encoding::percent_decode_str;
use serde_json::Value;

// The LRCLIB interface, which can also be self-hosted. Looking there tells a third party what is
// playing, so it happens only when asked for.
const DEFAULT_LIBRARY: &str = "https://lrclib.net";
const FETCH_ENV: &str = "TF790_FETCH_LYRICS";
const LIBRARY_ENV: &str = "TF790_LYRICS_URL";
// The library itself may ask other sources for a song it does not know, so it can be slow.
const FETCH_TIMEOUT: Duration = Duration::from_secs(15);
// Bounds the read, not the result: an hour of lyrics is about 100 KiB.
const SIZE_LIMIT: u64 = 1024 * 1024;
// Going back and forth between tracks must not repeat the request each time.
const REMEMBERED_TRACKS: usize = 32;
// A line that is cut here is far longer than the panel can show.
const MAX_LINE_CHARS: usize = 300;
// No chorus comes back this often. Without a limit, a small file could repeat a long line until the
// memory is full.
const MAX_TIMES_PER_LINE: usize = 100;
// `<999999:999999.999>`
const MAX_WORD_TIME_BYTES: usize = 19;
// All lines travel in one message. Leave room for what surrounds them.
const MAX_MESSAGE_BYTES: usize = MAX_JSON_BYTES - 1024;
// Another recording of the song has other timings.
const DURATION_TOLERANCE_S: f64 = 3.0;

/// Where the player says its lyrics or its music are.
#[derive(Clone, Default, PartialEq)]
pub struct Source {
    text: Option<String>,
    url: Option<String>,
}

impl Source {
    pub fn new(text: Option<String>, url: Option<String>) -> Self {
        Self {
            text: text.map(|mut text| {
                text.truncate(text.floor_char_boundary(SIZE_LIMIT as usize));
                text
            }),
            // Only files have lyrics beside them, and the address of a web page may keep changing.
            url: url.filter(|url| url.starts_with("file://")),
        }
    }
}

pub fn may_fetch() -> bool {
    env::var(FETCH_ENV).ok().as_deref() == Some("1")
}

#[derive(Default)]
pub struct Library {
    remembered: Mutex<VecDeque<(PlayerSnapshot, Vec<LyricLine>)>>,
}

impl Library {
    /// Timed lyrics that need no request: from the player, beside the music, or from an earlier
    /// `fetch`, best source first.
    pub fn find(&self, track: &PlayerSnapshot, source: &Source) -> Option<Vec<LyricLine>> {
        let local = source
            .text
            .as_deref()
            .map(parse)
            .into_iter()
            .chain(
                source
                    .url
                    .as_deref()
                    .and_then(beside)
                    .map(|path| read(&path).map(|text| parse(&text)).unwrap_or_default()),
            )
            .find(|lines| !lines.is_empty());
        local.or_else(|| {
            self.remembered
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .find(|(remembered, _)| remembered.same_track(track))
                .map(|(_, lines)| lines.clone())
        })
    }

    /// Ask the online library. No lyrics is an ordinary result, not an error; an error means that
    /// asking again later may help.
    pub fn fetch(&self, track: &PlayerSnapshot) -> Result<Vec<LyricLine>> {
        if track.title.is_empty() || track.artist.is_empty() {
            return Ok(Vec::new());
        }
        let base = env::var(LIBRARY_ENV).unwrap_or_else(|_| DEFAULT_LIBRARY.to_owned());
        let lines = look_up(base.trim_end_matches('/'), track)?;
        let mut remembered = self
            .remembered
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        remembered.truncate(REMEMBERED_TRACKS - 1);
        remembered.push_front((track.clone(), lines.clone()));
        Ok(lines)
    }
}

// `/music/song.flac` has its lyrics in `/music/song.lrc`.
fn beside(url: &str) -> Option<PathBuf> {
    let path = percent_decode_str(url.strip_prefix("file://")?)
        .decode_utf8()
        .ok()?;
    Some(Path::new(path.as_ref()).with_extension("lrc"))
}

fn read(path: &Path) -> Result<String> {
    // Opening a FIFO or a device can block forever.
    if !std::fs::metadata(path)?.is_file() {
        bail!("not a regular file");
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(SIZE_LIMIT)
        .read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn look_up(base: &str, track: &PlayerSnapshot) -> Result<Vec<LyricLine>> {
    let duration = track.duration_us.unwrap_or(0) as f64 / 1_000_000.0;
    // Without a length there is no telling which recording this is. It is most likely a radio
    // station, whose position says nothing about the song anyway.
    if duration < 1.0 {
        return Ok(Vec::new());
    }
    let seconds = duration.round().to_string();
    let found = request(
        &format!("{base}/api/get"),
        &[
            ("track_name", &track.title),
            ("artist_name", &track.artist),
            ("album_name", track.album.as_deref().unwrap_or_default()),
            ("duration", &seconds),
        ],
    )?;
    if let Some(lines) = found.as_ref().and_then(timed_lyrics) {
        return Ok(lines);
    }
    // Players name albums and guests differently from the library, so accept another entry for the
    // song, as long as it is the same recording.
    let artist = track.artist.split(", ").next().unwrap_or_default();
    let found = request(
        &format!("{base}/api/search"),
        &[("track_name", &track.title), ("artist_name", artist)],
    )?;
    Ok(found
        .as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|entry| {
            entry["duration"]
                .as_f64()
                .is_some_and(|length| (length - duration).abs() <= DURATION_TOLERANCE_S)
        })
        .find_map(timed_lyrics)
        .unwrap_or_default())
}

fn timed_lyrics(entry: &Value) -> Option<Vec<LyricLine>> {
    let lines = parse(entry["syncedLyrics"].as_str()?);
    (!lines.is_empty()).then_some(lines)
}

// `None` means that the library does not know the song.
fn request(url: &str, query: &[(&str, &str)]) -> Result<Option<Value>> {
    let response = ureq::get(url)
        .query_pairs(query.iter().copied())
        .header(
            "User-Agent",
            concat!("tf790-media-host/", env!("CARGO_PKG_VERSION")),
        )
        .config()
        .timeout_global(Some(FETCH_TIMEOUT))
        .build()
        .call();
    let mut response = match response {
        Ok(response) => response,
        // Not only 404: the library also refuses some requests, such as those for very long tracks,
        // and would refuse them again. 429 asks for patience instead.
        Err(ureq::Error::StatusCode(400..=428 | 430..=499)) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(SIZE_LIMIT)
        .read_to_end(&mut bytes)?;
    Ok(Some(serde_json::from_slice(&bytes)?))
}

/// Read the LRC format. Text without a time cannot follow the music and is left out.
fn parse(text: &str) -> Vec<LyricLine> {
    let mut offset = 0;
    let mut lines: Vec<(i64, String)> = Vec::new();
    for line in text.trim_start_matches('\u{feff}').lines() {
        let mut rest = line.trim();
        let mut times = Vec::new();
        while let Some((tag, after)) = rest.strip_prefix('[').and_then(|rest| rest.split_once(']'))
        {
            if let Some(at) = timestamp(tag) {
                if times.len() < MAX_TIMES_PER_LINE {
                    times.push(at);
                }
            } else if let Some(value) = tag.strip_prefix("offset:") {
                offset = value.trim().parse().unwrap_or(0);
            } else {
                // `[Chorus]` after a time is part of the text; `[ar:…]` before one is skipped below.
                break;
            }
            rest = after.trim_start();
        }
        if times.is_empty() {
            continue;
        }
        let words = cut(without_word_times(rest));
        lines.extend(times.into_iter().map(|at| (at, words.clone())));
    }
    // One line of text may carry several times, so the file is not in order.
    lines.sort_by_key(|(at, _)| *at);
    let mut merged: Vec<(i64, String)> = Vec::new();
    for (at, text) in lines {
        match merged.last_mut() {
            // Translations share the time of the line they belong to.
            Some((last_at, last)) if *last_at == at => {
                if last.is_empty() {
                    *last = text;
                } else if !text.is_empty() && *last != text {
                    *last = cut(format!("{last} / {text}"));
                }
            }
            _ => merged.push((at, text)),
        }
    }
    let mut result: Vec<LyricLine> = merged
        .into_iter()
        .map(|(at, text)| LyricLine {
            // A positive offset means that everything comes earlier. Lines that would begin before
            // the track all begin with it, and the last of them is the current one.
            at_ms: u32::try_from(at.saturating_sub(offset).max(0)).unwrap_or(u32::MAX),
            text,
        })
        .collect();
    let mut bytes = 0;
    let fitting = result
        .iter()
        .take_while(|line| {
            bytes += serde_json::to_vec(line).map_or(MAX_MESSAGE_BYTES, |line| line.len() + 1);
            bytes <= MAX_MESSAGE_BYTES
        })
        .count();
    result.truncate(fitting);
    result
}

/// Shorten a text from a player to what can be of use on the panel.
pub fn cut(mut line: String) -> String {
    if let Some((end, _)) = line.char_indices().nth(MAX_LINE_CHARS) {
        line.truncate(end);
    }
    line
}

// `mm:ss`, `mm:ss.x`, `mm:ss.xx`, `mm:ss.xxx`, and the `mm:ss:xx` some programs write.
fn timestamp(tag: &str) -> Option<i64> {
    let digits = |text: &str| -> Option<i64> {
        (!text.is_empty() && text.len() <= 6 && text.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| text.parse().ok())
            .flatten()
    };
    let (minutes, rest) = tag.trim().split_once(':')?;
    let (seconds, fraction) = match rest.split_once(['.', ':']) {
        Some((seconds, fraction)) => (seconds, Some(fraction)),
        None => (rest, None),
    };
    let fraction = match fraction {
        Some(fraction) => digits(fraction)? * [100, 10, 1].get(fraction.len() - 1)?,
        None => 0,
    };
    Some((digits(minutes)? * 60 + digits(seconds)?) * 1000 + fraction)
}

// Karaoke files also mark single words: `<00:12.34>word`.
fn without_word_times(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        let (before, tagged) = rest.split_at(start);
        result.push_str(before);
        let end = tagged
            .bytes()
            .take(MAX_WORD_TIME_BYTES)
            .position(|byte| byte == b'>');
        rest = match end {
            Some(end) if timestamp(&tagged[1..end]).is_some() => &tagged[end + 1..],
            _ => {
                result.push('<');
                &tagged[1..]
            }
        };
    }
    result.push_str(rest);
    result.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    // The files people have follow no standard: repeated times, offsets, word times, headers.
    #[test]
    fn lrc_variants_become_ordered_lines() {
        let lines = parse(
            "\u{feff}[ar:Somebody]\r\n[offset:+500]\r\n[00:10.5][01:00]  Again \r\n\
             [00:02.50]<00:02.50>First <00:03.00>words\r\n[00:20:25]\r\nno time\r\n\
             [00:10.50]Encore\r\n[00:30.123][Chorus] a < b\r\n[0x:1]bad",
        );
        let lines: Vec<_> = lines
            .iter()
            .map(|line| (line.at_ms, line.text.as_str()))
            .collect();
        assert_eq!(
            lines,
            [
                (2_000, "First words"),
                (10_000, "Again / Encore"),
                (19_750, ""),
                (29_623, "[Chorus] a < b"),
                (59_500, "Again"),
            ]
        );
        assert!(parse("Just some words\nwithout times").is_empty());
        let early = parse("[offset:2000]\n[00:00.50]Artist\n[00:01.90]First words\n[00:05]Next");
        assert_eq!(early.len(), 3, "an offset must not merge lines: {early:?}");
        assert_eq!((early[1].at_ms, early[1].text.as_str()), (0, "First words"));
    }

    // A radio station names songs, but its position is not a position in them.
    #[test]
    fn tracks_without_a_length_are_not_looked_up() {
        let station = PlayerSnapshot {
            title: "Song".into(),
            artist: "Artist".into(),
            ..PlayerSnapshot::default()
        };
        // Nothing listens there, so asking would be an error.
        let found = look_up("http://127.0.0.1:1", &station);
        assert!(found.is_ok_and(|lines| lines.is_empty()));
    }

    // Files come from anywhere, and players pass on what a web page tells them. Each of these is one
    // file of the size limit that used to take gigabytes or minutes.
    #[test]
    fn small_files_do_not_cost_much() {
        let half = SIZE_LIMIT as usize / 2;
        let distinct: String = (0..half / 16)
            .map(|index| format!("[00:01]{index}\n"))
            .collect();
        for (name, file) in [
            (
                "one line at many times",
                "[00:01]".repeat(half / 7) + &"x".repeat(half),
            ),
            ("many lines at one time", distinct),
            (
                "open word times",
                "[00:01]".to_owned() + &"<".repeat(half * 2),
            ),
            ("open tags", "[".repeat(half * 2)),
        ] {
            let start = std::time::Instant::now();
            let lines = parse(&file);
            let took = start.elapsed();
            assert!(took < Duration::from_secs(3), "{name}: {took:?}");
            assert!(lines.len() <= 1, "{name}: {} lines", lines.len());
        }
    }

    // Any text must give ordered lines that fit one message.
    #[test]
    fn any_text_can_be_read() {
        const PIECES: [&str; 26] = [
            "[",
            "]",
            "<",
            ">",
            ":",
            ".",
            "-",
            "+",
            " ",
            "\n",
            "\r\n",
            "0",
            "9",
            "59",
            "000000",
            "999999",
            "[00:01]",
            "[01:02.34]",
            "<00:01.5>",
            "[offset:",
            "[ar:",
            "é",
            "東京",
            "\u{feff}",
            "\u{2028}",
            "word",
        ];
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut below = |limit: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 32) as usize % limit
        };
        for _ in 0..20_000 {
            let text: String = (0..below(60))
                .map(|_| PIECES[below(PIECES.len())])
                .collect();
            let lines = parse(&text);
            assert!(
                lines.is_sorted_by_key(|line| line.at_ms),
                "{text:?} gave {lines:?}"
            );
            assert!(
                lines
                    .iter()
                    .all(|line| line.text.chars().count() <= MAX_LINE_CHARS),
                "{text:?} gave {lines:?}"
            );
        }
    }

    // Everything goes into one protocol message, and one that is too large ends the connection.
    #[test]
    fn endless_lyrics_still_fit_one_message() {
        let file: String = (0..5000)
            .map(|index| {
                format!(
                    "[{}:{:02}.00]{}\n",
                    index / 60,
                    index % 60,
                    "\"é".repeat(400)
                )
            })
            .collect();
        let lines = parse(&file);
        assert!(lines.len() > 20);
        let message = media_protocol::ServerMessage::Lyrics { lines };
        assert!(serde_json::to_vec(&message).expect("plain data").len() <= MAX_JSON_BYTES);
    }
}
