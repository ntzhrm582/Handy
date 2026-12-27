//! Cuts a dictation into segments and accounts for the text of each one.
//!
//! Left to itself, Google's live model ends a segment every 8 to 11 seconds,
//! even in the middle of speech, and the words at the cut get no text at all.
//! So the cuts are made here, at real pauses. Every sample belongs to exactly
//! one segment, the next segment is sent only once the last is answered, and
//! a segment keeps its audio until its text has come back and looks complete.
//! Standard library only.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

const RATE: usize = 16_000;
const MS: usize = RATE / 1000;
/// 100 ms, as Google recommends.
pub const CHUNK: usize = 100 * MS;

/// A pause this long ends a segment. Shorter means text sooner, but
/// sentences cut in two.
const PAUSE: usize = 600 * MS;
/// Someone who talks without a break gets cut at shorter pauses.
const LONG: (usize, usize) = (12 * RATE, 300 * MS);
const VERY_LONG: (usize, usize) = (25 * RATE, 160 * MS);
/// With no pause at all (constant noise).
const LONGEST: usize = 60 * RATE;
/// Silence is cut into segments too, so that no answer has to wait for one
/// endless segment.
const SILENT: usize = 10 * RATE;
/// Voice in a row that counts as speech, not a click.
const SPEECH: usize = 80 * MS;
/// Text can still be changing after the voice detector hears nothing (quiet
/// speech). Wait for it to hold still.
const TEXT_STILL: usize = 300 * MS;
/// The same when the detector heard no speech in the whole segment.
const TEXT_STILL_UNHEARD: usize = 1200 * MS;
/// Without silence after them, the last words tend to go missing.
const END_SILENCE: usize = 300 * MS;

/// How long a sent segment may go unanswered; longer ones get more.
const ANSWER_WAIT: Duration = Duration::from_secs(4);
/// The final text comes before the acknowledgement; allow for a mix-up.
const TEXT_AFTER_ACK: Duration = Duration::from_millis(300);
/// How long to wait for the acknowledgement of an answered segment before
/// sending the next one.
const ACK_WAIT: Duration = Duration::from_millis(300);
const MAX_TRIES: u32 = 2;

/// Letters a final must leave out of its guess to count as lost speech.
const LOST_LETTERS: usize = 4;

#[derive(Debug, PartialEq)]
pub enum Message {
    Start,
    Audio(Vec<f32>),
    End,
}

#[derive(Debug, PartialEq)]
pub enum Due {
    /// The oldest segment's text. If it seems to miss some of the speech,
    /// `doubtful` has the audio to check it with.
    Text {
        text: String,
        doubtful: Option<Vec<f32>>,
    },
    /// The oldest segment got no answer: send everything open again, on a new
    /// connection.
    Resend,
}

#[derive(Default)]
struct Segment {
    audio: Vec<f32>,
    /// Samples the voice detector took for speech.
    voiced: usize,
    has_speech: bool,
    closed: bool,
    tries: u32,
    // What this connection has done with it.
    started: bool,
    sent: usize,
    ended: Option<Instant>,
    acknowledged: Option<Instant>,
    answered: bool,
    /// The latest guess, for audio after what `text` covers.
    guess: String,
    /// How long the audio was when the guess last changed.
    guess_changed: usize,
    text: String,
    /// A final left a word or two out of its guess: a correction, or a loss.
    cut_short: bool,
}

#[derive(Default)]
pub struct Segments {
    /// Oldest first. Only the first is ever being sent.
    open: VecDeque<Segment>,
    /// Current runs of silence and of voice.
    quiet: usize,
    voice: usize,
    /// Audio since anyone last spoke.
    idle: usize,
    /// Voice sent since the server last said anything.
    unanswered: usize,
    /// The last segment was settled before its acknowledgement, and until
    /// when to wait for that.
    unacknowledged: Option<Instant>,
}

impl Segments {
    /// Takes in audio. `voiced` is whether the detector hears speech in it.
    pub fn push(&mut self, samples: &[f32], voiced: bool) {
        if self.open.back().is_none_or(|segment| segment.closed) {
            self.open.push_back(Segment::default());
        }
        let segment = self.open.back_mut().expect("just added");
        segment.audio.extend(samples);
        self.idle += samples.len();
        if voiced {
            self.quiet = 0;
            self.voice += samples.len();
            segment.voiced += samples.len();
            if self.voice >= SPEECH {
                segment.has_speech = true;
                self.idle = 0;
            }
            if segment.started {
                self.unanswered += samples.len();
            }
        } else {
            self.voice = 0;
            self.quiet += samples.len();
        }

        let length = segment.audio.len();
        let pause = match length {
            _ if length >= VERY_LONG.0 => VERY_LONG.1,
            _ if length >= LONG.0 => LONG.1,
            _ => PAUSE,
        };
        let still = length - segment.guess_changed.min(length);
        segment.closed = length >= LONGEST
            || self.quiet >= pause
                && if segment.has_speech {
                    segment.guess.is_empty() || still >= TEXT_STILL
                } else if segment.guess.is_empty() && segment.text.is_empty() {
                    length >= SILENT
                } else {
                    still >= TEXT_STILL_UNHEARD
                };
    }

    /// Ends the current segment now.
    pub fn cut(&mut self) {
        if let Some(segment) = self.open.back_mut() {
            segment.closed = true;
        }
    }

    /// The user stopped: no more audio is coming.
    pub fn finish(&mut self) {
        if let Some(segment) = self.open.back_mut().filter(|segment| !segment.closed) {
            segment.audio.resize(segment.audio.len() + END_SILENCE, 0.0);
            segment.closed = true;
        }
    }

    pub fn is_empty(&self) -> bool {
        self.open.is_empty()
    }

    /// Whether a segment is on its way and not settled.
    pub fn is_sending(&self) -> bool {
        self.open.front().is_some_and(|segment| segment.started)
    }

    /// How long nobody has spoken.
    pub fn idle(&self) -> Duration {
        Duration::from_millis((self.idle / MS) as u64)
    }

    /// Whether there is any voice in the oldest segment.
    pub fn is_voiced(&self) -> bool {
        self.open.front().is_some_and(|segment| segment.voiced > 0)
    }

    /// Drops the guess, because better text for all of it is coming.
    pub fn forget_guess(&mut self) {
        if let Some(segment) = self.open.front_mut() {
            segment.guess.clear();
        }
    }

    /// Voice sent since the server last said anything.
    pub fn unanswered(&self) -> Duration {
        Duration::from_millis((self.unanswered / MS) as u64)
    }

    /// The next message to send, if there is one now. Starts no new segment
    /// if `leaving`.
    pub fn next_message(&mut self, now: Instant, leaving: bool) -> Option<Message> {
        let segment = self.open.front_mut()?;
        if !segment.started {
            if leaving || self.unacknowledged.is_some_and(|until| now < until) {
                return None;
            }
            segment.started = true;
            return Some(Message::Start);
        }
        let waiting = segment.audio.len() - segment.sent;
        if waiting >= CHUNK || (segment.closed && waiting > 0) {
            let end = segment.sent + waiting.min(CHUNK);
            let chunk = segment.audio[segment.sent..end].to_vec();
            segment.sent = end;
            return Some(Message::Audio(chunk));
        }
        if segment.closed && segment.ended.is_none() {
            segment.ended = Some(now);
            return Some(Message::End);
        }
        None
    }

    /// A new guess at the text; replaces the one before.
    pub fn guessed(&mut self, text: &str) {
        self.unanswered = 0;
        let text = text.trim();
        let Some(segment) = self.open.front_mut().filter(|segment| segment.started) else {
            return;
        };
        // Guesses that still hold the part that is already final.
        let text = match letters(&segment.text) {
            done if !done.is_empty() && letters(text).starts_with(&done) => {
                rest_after(text, &segment.text)
            }
            _ => text.to_string(),
        };
        if !text.is_empty() && text != segment.guess {
            segment.guess = text;
            segment.guess_changed = segment.audio.len();
            self.idle = 0;
        }
    }

    /// Final text.
    pub fn finalized(&mut self, text: &str) {
        self.unanswered = 0;
        let Some(segment) = self.open.front_mut().filter(|segment| segment.started) else {
            return;
        };
        segment.add_final(text.trim());
        // Before the segment's end, the server cut it: more is coming.
        segment.answered = segment.ended.is_some();
    }

    /// The server is done with a segment.
    pub fn acknowledged(&mut self, now: Instant) {
        self.unanswered = 0;
        if self.unacknowledged.take().is_some() {
            return;
        }
        if let Some(segment) = self.open.front_mut() {
            if segment.ended.is_some() {
                segment.acknowledged.get_or_insert(now);
            }
        }
    }

    /// Removes and returns the oldest segment once it is settled.
    pub fn due(&mut self, now: Instant) -> Option<Due> {
        let segment = self.open.front_mut()?;
        let ended = segment.ended?;
        let acknowledged = segment
            .acknowledged
            .is_some_and(|since| now.duration_since(since) >= TEXT_AFTER_ACK);
        if !segment.answered && !acknowledged {
            let wait =
                ANSWER_WAIT + Duration::from_millis((segment.audio.len() / RATE * 50) as u64);
            if now.duration_since(ended) < wait {
                return None;
            }
            segment.tries += 1;
            if segment.tries < MAX_TRIES {
                return Some(Due::Resend);
            }
        }
        if segment.acknowledged.is_none() {
            self.unacknowledged = Some(now + ACK_WAIT);
        }
        let mut segment = self.open.pop_front()?;
        segment.add_final("");
        let doubtful = (segment.cut_short || too_little(&segment.text, segment.voiced))
            .then_some(segment.audio);
        Some(Due::Text {
            text: segment.text,
            doubtful,
        })
    }

    /// Text on its way, to show.
    pub fn pending(&self) -> String {
        self.open.iter().fold(String::new(), |text, segment| {
            join(&join(&text, &segment.text), &segment.guess)
        })
    }

    /// Starts over with what is open, on a new connection.
    pub fn restart(&mut self) {
        self.unanswered = 0;
        self.unacknowledged = None;
        for segment in &mut self.open {
            *segment = Segment {
                audio: std::mem::take(&mut segment.audio),
                voiced: segment.voiced,
                has_speech: segment.has_speech,
                closed: segment.closed,
                tries: segment.tries,
                ..Segment::default()
            };
        }
    }

    /// All audio without settled text.
    pub fn into_audio(self) -> Vec<f32> {
        self.open
            .into_iter()
            .flat_map(|segment| segment.audio)
            .collect()
    }
}

impl Segment {
    /// Adds final text, and whatever its guess had beyond it.
    fn add_final(&mut self, text: &str) {
        let guess = std::mem::take(&mut self.guess);
        self.guess_changed = 0;
        let text = if letters(text).is_empty() {
            guess
        } else {
            let rest = rest_after(&guess, text);
            if letters(&rest).len() >= LOST_LETTERS {
                join(text, &rest)
            } else {
                self.cut_short |= !rest.is_empty();
                text.to_string()
            }
        };
        self.text = join(&self.text, &text);
    }
}

/// Whether `text` can't be all of this much speech. Slow Chinese has about 3
/// characters a second, and English more letters.
fn too_little(text: &str, voiced: usize) -> bool {
    let count = letters(text).len();
    if count == 0 {
        return voiced >= 500 * MS;
    }
    voiced >= 3 * RATE && count * 2 * RATE < voiced * 3
}

/// The text with more in it.
pub fn fuller(a: String, b: String) -> String {
    if letters(&b).len() > letters(&a).len() {
        b
    } else {
        a
    }
}

/// Puts two texts together, with a space only where English needs one.
pub fn join(left: &str, right: &str) -> String {
    format!("{left}{}{right}", gap(left, right))
}

pub fn gap(left: &str, right: &str) -> &'static str {
    let (Some(a), Some(b)) = (left.chars().next_back(), right.chars().next()) else {
        return "";
    };
    let opens = b.is_ascii_alphanumeric() || matches!(b, '"' | '\'' | '(' | '$');
    if a.is_ascii() && !a.is_whitespace() && !matches!(a, '(' | '"' | '\'') && opens {
        " "
    } else {
        ""
    }
}

/// Letters and digits only, lowercase, each with where it ends in `text`:
/// punctuation and capitals differ between a guess and its final.
fn indexed(text: &str) -> Vec<(char, usize)> {
    text.char_indices()
        .filter(|(_, c)| c.is_alphanumeric())
        .map(|(i, c)| (c.to_lowercase().next().unwrap_or(c), i + c.len_utf8()))
        .collect()
}

fn letters(text: &str) -> Vec<char> {
    indexed(text).into_iter().map(|(c, _)| c).collect()
}

/// The part of `guess` after what `text` covers. Empty if the two can't be
/// lined up, because typing speech twice is as bad as losing it.
fn rest_after(guess: &str, text: &str) -> String {
    let (guess_letters, text_letters) = (indexed(guess), letters(text));
    let plain: Vec<char> = guess_letters.iter().map(|(c, _)| *c).collect();
    let covered = if plain.starts_with(&text_letters) {
        text_letters.len()
    } else {
        // The final may have corrected words, so look for its ending near
        // where it should be.
        let tail = &text_letters[text_letters.len().saturating_sub(4)..];
        let slack = 2 + text_letters.len() / 5;
        if tail.len() < 4 {
            return String::new();
        }
        let Some(end) = plain
            .windows(tail.len())
            .enumerate()
            .filter(|(_, window)| *window == tail)
            .map(|(i, _)| i + tail.len())
            .filter(|end| end.abs_diff(text_letters.len()) <= slack)
            .min_by_key(|end| end.abs_diff(text_letters.len()))
        else {
            return String::new();
        };
        end
    };
    let start = covered
        .checked_sub(1)
        .and_then(|i| guess_letters.get(i))
        .map_or(0, |(_, end)| *end);
    guess[start..]
        .trim_start_matches(|c: char| !c.is_alphanumeric())
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: usize = 256;

    fn say(segments: &mut Segments, ms: usize) {
        for _ in 0..ms * MS / FRAME {
            segments.push(&[0.1; FRAME], true);
        }
    }

    fn pause(segments: &mut Segments, ms: usize) {
        for _ in 0..(ms * MS).div_ceil(FRAME) {
            segments.push(&[0.0; FRAME], false);
        }
    }

    fn send_all(segments: &mut Segments, now: Instant) -> Vec<Message> {
        std::iter::from_fn(|| segments.next_message(now, false)).collect()
    }

    fn text(text: &str) -> Option<Due> {
        Some(Due::Text {
            text: text.into(),
            doubtful: None,
        })
    }

    #[test]
    fn a_segment_ends_at_a_pause_and_its_final_settles_it() {
        let now = Instant::now();
        let mut segments = Segments::default();
        pause(&mut segments, 900);
        say(&mut segments, 1000);
        assert_eq!(send_all(&mut segments, now)[0], Message::Start);
        segments.guessed("这个 p r");
        assert_eq!(segments.pending(), "这个 p r");
        pause(&mut segments, 500);
        assert!(!send_all(&mut segments, now).contains(&Message::End));
        pause(&mut segments, 150);
        assert_eq!(send_all(&mut segments, now).last(), Some(&Message::End));
        assert_eq!(segments.due(now), None);
        segments.finalized("这个 PR。");
        assert_eq!(segments.due(now), text("这个 PR。"));
        assert_eq!(segments.pending(), "");
    }

    #[test]
    fn the_next_segment_waits_for_the_answer() {
        let now = Instant::now();
        let mut segments = Segments::default();
        say(&mut segments, 1000);
        pause(&mut segments, 700);
        send_all(&mut segments, now);
        say(&mut segments, 1000);
        assert!(send_all(&mut segments, now).is_empty());
        segments.finalized("一");
        assert_eq!(segments.due(now), text("一"));
        assert!(send_all(&mut segments, now).is_empty());
        segments.acknowledged(now);
        assert_eq!(send_all(&mut segments, now)[0], Message::Start);
    }

    #[test]
    fn talking_without_a_break_is_cut_at_a_short_pause() {
        let mut segments = Segments::default();
        say(&mut segments, 11_000);
        pause(&mut segments, 320);
        say(&mut segments, 2000);
        assert_eq!(segments.open.len(), 1);
        pause(&mut segments, 320);
        say(&mut segments, 1000);
        assert_eq!(segments.open.len(), 2);
    }

    #[test]
    fn quiet_speech_the_detector_misses_is_still_cut_and_kept() {
        let now = Instant::now();
        let mut segments = Segments::default();
        pause(&mut segments, 3000);
        send_all(&mut segments, now);
        segments.guessed("小声说");
        pause(&mut segments, 1000);
        segments.guessed("小声说话");
        pause(&mut segments, 1000);
        assert_eq!(segments.open.len(), 1);
        assert!(segments.idle() < Duration::from_millis(1100));
        pause(&mut segments, 400);
        send_all(&mut segments, now);
        segments.finalized("小声说话。");
        assert_eq!(segments.due(now), text("小声说话。"));
    }

    #[test]
    fn an_unanswered_segment_is_sent_again_then_checked() {
        let now = Instant::now();
        let mut segments = Segments::default();
        say(&mut segments, 1000);
        segments.finish();
        let first = send_all(&mut segments, now);
        let later = now + ANSWER_WAIT * 2;
        assert_eq!(segments.due(later), Some(Due::Resend));
        segments.restart();
        assert_eq!(send_all(&mut segments, later), first);
        let Some(Due::Text { text, doubtful }) = segments.due(later + ANSWER_WAIT * 2) else {
            panic!("not settled");
        };
        assert_eq!(text, "");
        assert!(doubtful.unwrap().len() >= 15_000);
        assert!(segments.is_empty());
    }

    #[test]
    fn a_final_much_shorter_than_the_speech_is_doubted() {
        let now = Instant::now();
        let mut segments = Segments::default();
        say(&mut segments, 10_000);
        segments.finish();
        send_all(&mut segments, now);
        segments.finalized("就一点。");
        assert!(matches!(
            segments.due(now),
            Some(Due::Text { doubtful: Some(audio), .. }) if audio.len() >= 9 * RATE
        ));
    }

    #[test]
    fn a_final_that_stops_halfway_is_completed_from_the_guess() {
        let now = Instant::now();
        let mut segments = Segments::default();
        say(&mut segments, 2000);
        send_all(&mut segments, now);
        segments.guessed("front left This is the dummy output module.");
        segments.finish();
        send_all(&mut segments, now);
        segments.finalized("Front left.");
        assert_eq!(
            segments.due(now),
            text("Front left. This is the dummy output module.")
        );
    }

    #[test]
    fn a_cut_made_by_the_server_keeps_the_segment_open() {
        let now = Instant::now();
        let mut segments = Segments::default();
        say(&mut segments, 2000);
        send_all(&mut segments, now);
        segments.finalized("第一句。");
        segments.guessed("第一句第二");
        assert_eq!(segments.pending(), "第一句。第二");
        segments.finish();
        send_all(&mut segments, now);
        assert_eq!(segments.due(now), None);
        segments.finalized("第二句。");
        assert_eq!(segments.due(now), text("第一句。第二句。"));
    }

    #[test]
    fn silence_is_acknowledged_without_text() {
        let now = Instant::now();
        let mut segments = Segments::default();
        pause(&mut segments, 10_000);
        send_all(&mut segments, now);
        segments.acknowledged(now);
        assert_eq!(segments.due(now + TEXT_AFTER_ACK), text(""));
        pause(&mut segments, 55_000);
        assert!(segments.idle() >= Duration::from_secs(60));
    }

    #[test]
    fn spaces_only_between_english() {
        assert_eq!(join("Done.", "Next one"), "Done. Next one");
        assert_eq!(join("说完了。", "Next"), "说完了。Next");
        assert_eq!(join("deadline", "是周五"), "deadline是周五");
        assert_eq!(join("", "Hi"), "Hi");
    }

    // ---- A long dictation against a server that misbehaves at random ----

    struct Random(u64);

    impl Random {
        fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n
        }
    }

    /// Word `n` sounds like the number n + 1 and is written as one character.
    fn word(sound: f32) -> char {
        char::from_u32(0x4e00 + sound as u32).unwrap()
    }

    fn heard(audio: &[f32]) -> String {
        let mut words = String::new();
        let mut last = 0.0;
        for &sample in audio {
            if sample != 0.0 && sample != last {
                words.push(word(sample));
            }
            last = sample;
        }
        words
    }

    fn checked(text: String, doubtful: Option<Vec<f32>>) -> String {
        match doubtful {
            Some(audio) => fuller(text, heard(&audio)),
            None => text,
        }
    }

    /// Returns what was said, what was typed, and how often each fault hit.
    fn dictate(seed: u64) -> (String, String, [u32; 5]) {
        let mut random = Random(seed * 7919 + 1);
        let mut segments = Segments::default();
        let (mut said, mut typed) = (String::new(), String::new());
        let mut faults = [0; 5];
        let start = Instant::now();

        let mut script = Vec::new();
        for n in 0..150 {
            script.extend(std::iter::repeat_n((n + 1) as f32, 160 * MS / FRAME));
            said.push(word((n + 1) as f32));
            let quiet = match random.below(10) {
                0 => 700 + random.below(4000),
                1..=3 => 200 + random.below(300),
                _ => 32,
            };
            script.extend(std::iter::repeat_n(0.0, quiet as usize * MS / FRAME));
        }

        // The server: its audio, and answers under way (time, final, ack).
        let mut audio: Vec<f32> = Vec::new();
        let mut answers: VecDeque<(Instant, Option<String>, bool)> = VecDeque::new();
        let mut script = script.into_iter();
        let mut stopped = false;
        for step in 0u32.. {
            assert!(step < 100_000, "never finished");
            let now = start + Duration::from_millis(16) * step;
            match script.next() {
                Some(sound) => segments.push(&[sound; FRAME], sound != 0.0),
                None if !stopped => {
                    stopped = true;
                    segments.finish();
                }
                None => {}
            }
            let mut lost = random.below(1500) == 0;
            faults[0] += u32::from(lost);
            while let Some(message) = segments.next_message(now, false) {
                match message {
                    Message::Start => audio.clear(),
                    Message::Audio(chunk) => {
                        audio.extend(chunk);
                        segments.guessed(&heard(&audio));
                    }
                    Message::End => {
                        let text = heard(&audio);
                        let half: String = text.chars().take(text.chars().count() / 3).collect();
                        let at = now + Duration::from_millis(200 + random.below(1500));
                        let fault = random.below(12) as usize;
                        if (1..5).contains(&fault) {
                            faults[fault] += 1;
                        }
                        match fault {
                            // No answer at all, or only an acknowledgement.
                            1 => {}
                            2 => answers.push_back((at, None, true)),
                            // A final for only the first part, or no
                            // acknowledgement.
                            3 => answers.push_back((at, Some(half), true)),
                            4 => answers.push_back((at, Some(text), false)),
                            _ => answers.push_back((at, Some(text), true)),
                        }
                    }
                }
            }
            while answers.front().is_some_and(|(at, ..)| *at <= now) {
                let (_, text, acknowledged) = answers.pop_front().unwrap();
                if let Some(text) = text {
                    segments.finalized(&text);
                }
                if let Some(Due::Text { text, doubtful }) = segments.due(now) {
                    typed.push_str(&checked(text, doubtful));
                }
                if acknowledged {
                    segments.acknowledged(now);
                }
            }
            match segments.due(now) {
                Some(Due::Text { text, doubtful }) => typed.push_str(&checked(text, doubtful)),
                Some(Due::Resend) => lost = true,
                None => {}
            }
            if lost {
                segments.restart();
                answers.clear();
            }
            if stopped && segments.is_empty() {
                break;
            }
        }
        (said, typed, faults)
    }

    #[test]
    fn a_misbehaving_server_loses_and_repeats_nothing() {
        let mut total = [0; 5];
        for seed in 1..=60 {
            let (said, typed, faults) = dictate(seed);
            assert_eq!(typed, said, "seed {seed}");
            for (sum, n) in total.iter_mut().zip(faults) {
                *sum += n;
            }
        }
        assert!(total.iter().all(|&n| n > 50), "faults tried: {total:?}");
        println!("faults survived: {total:?}");
    }
}
