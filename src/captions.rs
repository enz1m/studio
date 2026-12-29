//! Writes down what is said, with the desktop's own speech recognition.

use crate::project::{Caption, Edit, MICROPHONE, Project, SOUND};
use crate::sound::{self, RATE};
use crate::still::{self, Span};
use enzui_ai::{Audio, Client, Error, Options};
use std::path::{Path, PathBuf};
use std::time::Duration;

const HEARD: u32 = 16_000;
// Seconds of speech in one request, below what the service takes.
const LONGEST: f64 = 110.;
const LETTERS: usize = 42;

/// Why there are no captions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Silence {
    Nothing,
    Missing,
    Declined,
    Failed,
}

#[derive(Clone, Debug, PartialEq)]
struct Word {
    text: String,
    start: f64,
    end: f64,
}

/// The sound that is listened to for speech.
#[must_use]
pub fn speech(folder: &Path) -> PathBuf {
    let microphone = folder.join(MICROPHONE);
    if microphone.is_file() {
        microphone
    } else {
        folder.join(SOUND)
    }
}

/// Listens to what is said in a recording. Everything stays on the computer.
///
/// # Errors
///
/// Says why there is nothing to read.
pub async fn write(project: Project) -> Result<Vec<Caption>, Silence> {
    let file = speech(&project.folder);
    let (spoken, samples) = tokio::task::spawn_blocking(move || {
        let spoken = still::merge(sound::spoken(&file));
        let samples = sound::voice(&file, &spoken, RATE / HEARD);
        (spoken, samples)
    })
    .await
    .map_err(|_| Silence::Failed)?;
    if spoken.is_empty() {
        return Err(Silence::Nothing);
    }
    let client = Client::session().await.map_err(|error| why(&error))?;
    let mut words = Vec::new();
    for part in requests(&spoken) {
        // A breath between stretches keeps their words apart.
        let mut pcm = Vec::new();
        for samples in &samples[part.clone()] {
            pcm.extend(samples.iter().flat_map(|value| value.to_le_bytes()));
            pcm.extend(std::iter::repeat_n(0, HEARD as usize / 4 * 2));
        }
        let audio = Audio::from_pcm_s16le(HEARD, 1, &pcm).map_err(|_| Silence::Failed)?;
        let options = Options::new()
            .language("auto")
            .timeout(Duration::from_secs(600));
        let heard = client.transcribe(audio, options).await;
        let heard = heard.map_err(|error| why(&error))?.result().await;
        let text = heard.map_err(|error| why(&error))?.text;
        words.extend(place(&text, &spoken[part]));
    }
    let captions = lines(&words);
    if captions.is_empty() {
        Err(Silence::Nothing)
    } else {
        Ok(captions)
    }
}

fn why(error: &Error) -> Silence {
    eprintln!("no captions: {error}");
    match error {
        Error::NotInstalled { .. } | Error::Disabled | Error::Unavailable => Silence::Missing,
        Error::Denied | Error::Cancelled => Silence::Declined,
        _ => Silence::Failed,
    }
}

fn requests(spoken: &[Span]) -> Vec<std::ops::Range<usize>> {
    let mut parts: Vec<std::ops::Range<usize>> = Vec::new();
    let mut length = 0.;
    for (i, [start, end]) in spoken.iter().enumerate() {
        let more = end - start + 0.25;
        match parts.last_mut() {
            Some(part) if length + more < LONGEST => part.end = i + 1,
            _ => {
                parts.push(i..i + 1);
                length = 0.;
            }
        }
        length += more;
    }
    parts
}

fn weight(word: &str) -> f64 {
    let letters = word.chars().filter(|c| c.is_alphanumeric()).count() as f64;
    let pause = if word.ends_with(['.', '?', '!', ',', ':', ';']) {
        1.
    } else {
        0.
    };
    letters + 1.5 + pause
}

// Finds the time of each word: whole words go to the stretch of speech whose
// length suits them, best where a sentence ends with it.
fn place(text: &str, spoken: &[Span]) -> Vec<Word> {
    let words: Vec<&str> = text.split_whitespace().collect();
    let mut before = vec![0.];
    for word in &words {
        before.push(before[before.len() - 1] + weight(word));
    }
    let all = before[words.len()];
    let length = |[start, end]: &Span| end - start;
    let time: f64 = spoken.iter().map(length).sum();
    if words.is_empty() || time <= 0. {
        return Vec::new();
    }
    // costs[k][n]: the best way to give the first n words to the first k stretches.
    let mut costs = vec![vec![f64::MAX; words.len() + 1]; spoken.len() + 1];
    let mut from = vec![vec![0; words.len() + 1]; spoken.len() + 1];
    costs[0][0] = 0.;
    for (k, stretch) in spoken.iter().enumerate() {
        let room = length(stretch) / time * all;
        for start in 0..=words.len() {
            let cost = costs[k][start];
            if cost == f64::MAX {
                continue;
            }
            for end in start..=words.len() {
                let given = before[end] - before[start];
                let off = given - room;
                let sentence = end == words.len()
                    || end > 0 && words[end - 1].ends_with(['.', '?', '!', ',', ':', ';']);
                let cost = cost + off * off / (room + 4.) + if sentence { 0. } else { 2. };
                if cost < costs[k + 1][end] {
                    costs[k + 1][end] = cost;
                    from[k + 1][end] = start;
                }
                if given > 3. * room + 30. {
                    break;
                }
            }
        }
    }
    let mut placed = Vec::new();
    let mut end = words.len();
    for k in (1..=spoken.len()).rev() {
        let start = from[k][end];
        let [first, last] = spoken[k - 1];
        let pace = (last - first) / (before[end] - before[start]).max(0.01);
        for n in (start..end).rev() {
            placed.push(Word {
                text: words[n].to_owned(),
                start: first + (before[n] - before[start]) * pace,
                end: first + (before[n + 1] - before[start]) * pace,
            });
        }
        end = start;
    }
    placed.reverse();
    placed
}

fn joined(words: &[Word], letters: usize) -> Vec<Caption> {
    let mut captions: Vec<Caption> = Vec::new();
    for word in words {
        match captions.last_mut() {
            Some(last) if last.text.chars().count() + 1 + word.text.chars().count() <= letters => {
                last.text.push(' ');
                last.text.push_str(&word.text);
                last.end = word.end;
            }
            _ => captions.push(Caption {
                start: word.start,
                end: word.end,
                text: word.text.clone(),
            }),
        }
    }
    captions
}

fn lines(words: &[Word]) -> Vec<Caption> {
    let mut letters = 0;
    let phrases = words.chunk_by(|word, next| {
        letters += word.text.chars().count() + 1;
        let sentence = word.text.ends_with(['.', '?', '!']) && letters > 13;
        let same = next.start - word.end < 0.4 && !sentence;
        if !same {
            letters = 0;
        }
        same
    });
    let mut captions: Vec<Caption> = phrases
        .flat_map(|phrase| {
            let full = joined(phrase, LETTERS);
            // The narrowest lines of that number are about equally long.
            (LETTERS / 2..LETTERS)
                .map(|letters| joined(phrase, letters))
                .find(|lines| lines.len() == full.len())
                .unwrap_or(full)
        })
        .collect();
    // Short ones stay a little longer where nothing follows.
    for i in 0..captions.len() {
        let next = captions.get(i + 1).map_or(f64::MAX, |next| next.start);
        captions[i].end = (captions[i].end + 0.3).min(next);
    }
    captions
}

/// The number of the word that is said when `part` of a caption is over.
#[must_use]
pub fn word_at(text: &str, part: f64) -> usize {
    let weights: Vec<f64> = text.split_whitespace().map(weight).collect();
    let mut left = part * weights.iter().sum::<f64>();
    let past = weights.iter().position(|weight| {
        left -= weight;
        left < 0.
    });
    past.unwrap_or(weights.len().saturating_sub(1))
}

/// Shorten quiet gaps between caption lines. Leave room for soft
/// consonants on both sides, and skip gaps with untranscribed speech.
#[must_use]
pub fn pauses(edit: &Edit, wave: &[f32]) -> Vec<[f64; 2]> {
    let rate = crate::sound::WAVE as f64;
    edit.captions
        .windows(2)
        .filter_map(|pair| {
            let from = pair[0].end + 0.2;
            let to = pair[1].start - 0.2;
            if pair[1].start - pair[0].end < 1. || edit.video_time(to) - edit.video_time(from) < 0.5
            {
                return None;
            }
            let quiet = wave.get((from * rate).ceil() as usize..(to * rate).floor() as usize)?;
            (!quiet.is_empty() && quiet.iter().all(|v| *v < 0.006)).then_some([from, to])
        })
        .collect()
}

/// Only offer explicit hesitations, never ambiguous phrases such as "like".
pub fn fillers(edit: &Edit) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    for (i, line) in edit.captions.iter().enumerate() {
        for (n, word) in line.text.split_whitespace().enumerate() {
            let bare = word.trim_matches(|c: char| c.is_ascii_punctuation());
            if ["um", "uh", "uhm"]
                .iter()
                .any(|w| bare.eq_ignore_ascii_case(w))
            {
                found.push((i, n));
            }
        }
    }
    found
}

/// Work backwards so splitting a caption preserves the remaining indices.
pub fn cut_fillers(edit: &mut Edit, quiet: impl Fn(f64, f64) -> f64) -> Option<f64> {
    let mut first = None;
    for (i, n) in fillers(edit).into_iter().rev() {
        if let Some(at) = cut_word(edit, i, n, &quiet) {
            first = Some(at);
        }
    }
    first
}

/// Use the same boundaries as the word lighting. Keep both pieces in
/// recording time so a second cut never has to guess over a missing word.
pub fn cut_word(
    edit: &mut Edit,
    i: usize,
    n: usize,
    quiet: impl Fn(f64, f64) -> f64,
) -> Option<f64> {
    let line = edit.captions.get(i)?;
    let words: Vec<_> = line.text.split_whitespace().collect();
    let word = *words.get(n)?;
    let total: f64 = words.iter().copied().map(weight).sum();
    let before: f64 = words[..n].iter().copied().map(weight).sum();
    let unit = (line.end - line.start) / total;
    let length = weight(word) * unit;
    let start = line.start + before * unit;
    // Keep a quiet gap from swallowing its neighbour, even for short words.
    let radius = (length * 0.24).min(0.1);
    let from = if n == 0 {
        line.start
    } else {
        quiet(start, radius).clamp(line.start, line.end)
    };
    let to = if n + 1 == words.len() {
        line.end
    } else {
        quiet(start + length, radius).clamp(line.start, line.end)
    };
    if to <= from || edit.video_time(to) <= edit.video_time(from) {
        return None;
    }
    let mut parts = Vec::new();
    if n > 0 {
        parts.push(Caption {
            start: line.start,
            end: from,
            text: words[..n].join(" "),
        });
    }
    if n + 1 < words.len() {
        parts.push(Caption {
            start: to,
            end: line.end,
            text: words[n + 1..].join(" "),
        });
    }
    if !edit.cut(from, to) {
        return None;
    }
    edit.captions.splice(i..=i, parts);
    Some(edit.video_time(from))
}

/// The captions as a file that players and websites read.
#[must_use]
pub fn file(edit: &Edit) -> String {
    use std::fmt::Write as _;
    let clock = |t: f64| {
        let all = (t.max(0.) * 1000.).round() as u64;
        let (seconds, thousandths) = (all / 1000, all % 1000);
        let (minutes, seconds) = (seconds / 60, seconds % 60);
        format!(
            "{:02}:{:02}:{seconds:02},{thousandths:03}",
            minutes / 60,
            minutes % 60
        )
    };
    let mut lines = String::new();
    let mut number = 0;
    for caption in &edit.captions {
        let [from, to] = [caption.start, caption.end].map(|t| edit.video_time(t));
        let text = caption.text.trim();
        // What was cut out is not said.
        if to - from < 0.05 || text.is_empty() {
            continue;
        }
        number += 1;
        let _ = write!(
            lines,
            "{number}\n{} --> {}\n{text}\n\n",
            clock(from),
            clock(to)
        );
    }
    lines
}

// Import in video time so the same list can be pasted back after cuts.
pub(crate) fn parse(edit: &Edit, input: &str) -> Option<Vec<Caption>> {
    fn stamp(s: &str) -> Option<f64> {
        let mut parts = s.split(':').rev();
        let seconds = parts.next()?.replace(',', ".").parse::<f64>().ok()?;
        let minutes = parts.next().unwrap_or("0").parse::<u32>().ok()?;
        let hours = parts.next().unwrap_or("0").parse::<u32>().ok()?;
        if parts.next().is_some() || !seconds.is_finite() || seconds < 0. {
            return None;
        }
        Some(f64::from(hours) * 3600. + f64::from(minutes) * 60. + seconds)
    }
    let mut cues: Vec<Caption> = Vec::new();
    let mut lines = input
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .peekable();
    if lines.peek().is_some_and(|s| s.starts_with("WEBVTT")) {
        lines.next();
    }
    let mut last = 0.;
    let mut blank = true;
    while let Some(line) = lines.next() {
        if line.is_empty() {
            blank = true;
            continue;
        }
        if blank && !line.contains("-->") && lines.peek().is_some_and(|s| s.contains("-->")) {
            continue;
        }
        if let Some((a, b)) = line.split_once("-->").or_else(|| line.split_once(" - ")) {
            let start = stamp(a.trim())?;
            let (time, text) = b
                .trim()
                .split_once(char::is_whitespace)
                .unwrap_or((b.trim(), ""));
            let end = stamp(time)?;
            if start < last || end <= start || end > edit.length() + 0.001 {
                return None;
            }
            last = end;
            let text = if ["align:", "position:", "line:", "size:", "vertical:"]
                .iter()
                .any(|k| text.starts_with(k))
            {
                ""
            } else {
                text.trim()
            };
            cues.push(Caption {
                start: edit.source_time(start),
                end: edit.source_time(end),
                text: text.into(),
            });
        } else {
            if blank {
                return None;
            }
            let cue = cues.last_mut()?;
            if !cue.text.is_empty() {
                cue.text.push('\n');
            }
            cue.text.push_str(line);
        }
        blank = false;
    }
    (!cues.is_empty() && cues.iter().all(|c| !c.text.is_empty() && c.end > c.start)).then_some(cues)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timed_lines_use_the_edited_clock() {
        let recording = crate::project::Recording {
            version: 1,
            created: 0,
            source: crate::project::SourceKind::Window,
            width: 100,
            height: 100,
            scale: 1.,
            duration: 10.,
            media: None,
        };
        let mut edit = Edit::new(String::new(), &recording);
        edit.clips[0].start = 2.;
        edit.captions = parse(
            &edit,
            "WEBVTT\n\n00:01.000 --> 00:03.500\nFirst\nline\n\n00:04 - 00:05 Next",
        )
        .unwrap();
        assert_eq!(edit.captions[0].end, 5.5);
        assert_eq!(parse(&edit, &file(&edit)).unwrap(), edit.captions);
        assert!(parse(&edit, "0:04 - 0:03 Bad").is_none());
    }

    #[test]
    fn cutting_a_word_keeps_both_sides_in_recording_time() {
        let rec = crate::project::Recording {
            version: 1,
            created: 0,
            source: crate::project::SourceKind::Window,
            width: 100,
            height: 100,
            scale: 1.,
            duration: 5.,
            media: None,
        };
        let mut edit = Edit::new(String::new(), &rec);
        edit.captions.push(Caption {
            start: 1.,
            end: 4.,
            text: "one two six".into(),
        });
        assert_eq!(cut_word(&mut edit, 0, 1, |t, _| t), Some(2.));
        assert_eq!(edit.length(), 4.);
        assert_eq!(edit.captions[0].text, "one");
        assert_eq!(edit.captions[0].end, 2.);
        assert_eq!(edit.captions[1].text, "six");
        assert_eq!(edit.captions[1].start, 3.);
        let mut wave = vec![0.; 100];
        assert!(pauses(&edit, &wave).is_empty()); // already cut
        edit.clips = Edit::new(String::new(), &rec).clips;
        assert_eq!(pauses(&edit, &wave), vec![[2.2, 2.8]]);
        wave[50] = 0.1;
        assert!(pauses(&edit, &wave).is_empty());
    }

    #[test]
    fn filler_cuts_keep_surrounding_words() {
        let rec = crate::project::Recording {
            version: 1,
            created: 0,
            source: crate::project::SourceKind::Window,
            width: 100,
            height: 100,
            scale: 1.,
            duration: 8.,
            media: None,
        };
        let mut edit = Edit::new(String::new(), &rec);
        edit.captions.push(Caption {
            start: 1.,
            end: 7.,
            text: "Um, I like uh plums.".into(),
        });
        assert_eq!(cut_fillers(&mut edit, |t, _| t), Some(1.));
        assert_eq!(
            edit.captions
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            ["I like", "plums."]
        );
        assert!(edit.length() < 8.);
        assert!(fillers(&edit).is_empty());
    }

    #[test]
    fn words_follow_the_pauses() {
        let text = "Open the store. Then choose an app you like, and install it.";
        let words = place(text, &[[1., 2.2], [5., 7.4], [9., 10.1]]);
        let captions = lines(&words);
        let texts: Vec<_> = captions.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Open the store.",
                "Then choose an app you like,",
                "and install it."
            ]
        );
        assert!((captions[1].start - 5.).abs() < 0.01);
        assert_eq!(word_at("one two three", 0.99), 2);

        let even = lines(&place(
            "I opened the tomato soup, and there it is.",
            &[[0., 3.]],
        ));
        assert_eq!(even.len(), 1);
        let even = lines(&place(
            "Now I opened the tomato soup, and there it is.",
            &[[0., 3.]],
        ));
        assert_eq!(even[1].text, "soup, and there it is.");
    }
}
