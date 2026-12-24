//! Turns the live model's messages into text that is safe to type.
//!
//! For each stretch of speech the model sends guesses that replace one
//! another (interims), then one final text. In practice a final can go
//! missing, or cover only the first part of what the interims held; what the
//! interims had is kept then, so no speech is lost. Standard library only.

use std::time::{Duration, Instant};

/// How long a finished stretch waits for its final. Late ones have been seen
/// to take 2.6 seconds.
const FINAL_WAIT: Duration = Duration::from_secs(4);
/// Letters a final must leave out before they count as lost speech. The next
/// stretch's first words often show up early at the end of an interim.
const LOST_LETTERS: usize = 8;

#[derive(Default)]
pub struct Turns {
    /// The stretch being spoken.
    interim: String,
    /// A stretch that ended but has no final yet, and when it ended.
    ended: Option<(String, Instant)>,
    /// What the last final left out of its interim.
    leftover: String,
    /// The last text handed out, to recognise repeats.
    last: String,
    /// `last` came from an interim, so its final may still come.
    guessed: bool,
}

impl Turns {
    /// Everything heard but not handed out yet.
    pub fn pending(&self) -> String {
        let ended = self.ended.as_ref().map_or("", |(text, _)| text);
        [ended, &self.leftover, &self.interim]
            .into_iter()
            .fold(String::new(), |text, part| join(&text, part))
    }

    pub fn is_idle(&self) -> bool {
        self.pending().is_empty()
    }

    /// A new guess. Returns text to type if it shows that earlier text will
    /// get no final. `speaking` is false between an end of speech and the
    /// next start: a guess then still belongs to the stretch that ended.
    pub fn interim(&mut self, text: &str, speaking: bool) -> Option<String> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        if !speaking {
            if let Some((ended, _)) = &mut self.ended {
                *ended = text.to_string();
                return None;
            }
            // Its final already came.
            if letters(&self.last) == letters(text) {
                return None;
            }
        }
        self.interim = text.to_string();
        let leftover = std::mem::take(&mut self.leftover);
        (letters(&leftover).len() >= LOST_LETTERS && !shares_start(&leftover, text))
            .then(|| self.hand_out(leftover, true))
            .flatten()
    }

    /// The final text of the oldest open stretch.
    pub fn finished(&mut self, text: &str) -> Option<String> {
        let text = text.trim();
        let guess = match self.ended.take() {
            Some((ended, _)) => ended,
            None => {
                if self.interim.is_empty() && self.guessed && same_speech(&self.last, text) {
                    // Too late: its interim was already handed out.
                    self.guessed = false;
                    return None;
                }
                std::mem::take(&mut self.interim)
            }
        };
        if letters(text).is_empty() {
            return self.hand_out(guess, true);
        }
        let earlier = std::mem::take(&mut self.leftover);
        let earlier = if letters(&earlier).len() >= LOST_LETTERS && !shares_start(&earlier, text) {
            earlier
        } else {
            String::new()
        };
        self.leftover = rest_after(&guess, text);
        self.hand_out(join(&earlier, text), false)
    }

    pub fn speech_ended(&mut self, now: Instant) -> Option<String> {
        if self.interim.is_empty() {
            return None;
        }
        let interim = std::mem::take(&mut self.interim);
        let missed = self.ended.replace((interim, now));
        missed.and_then(|(text, _)| self.hand_out(text, true))
    }

    /// Hands out a stretch whose final is overdue.
    pub fn overdue(&mut self, now: Instant) -> Option<String> {
        let (_, since) = self.ended.as_ref()?;
        if now.duration_since(*since) < FINAL_WAIT {
            return None;
        }
        let (text, _) = self.ended.take()?;
        self.hand_out(text, true)
    }

    /// Hands out everything left, at the end.
    pub fn flush(&mut self) -> Option<String> {
        let mut text = self.ended.take().map_or(String::new(), |(text, _)| text);
        let leftover = std::mem::take(&mut self.leftover);
        // With nothing after it, even a short leftover is real speech.
        text = join(&text, &leftover);
        text = join(&text, &std::mem::take(&mut self.interim));
        self.hand_out(text, true)
    }

    /// Forgets what is open; its audio will be sent again.
    pub fn restart(&mut self) {
        self.interim.clear();
        self.ended = None;
        self.leftover.clear();
        self.guessed = false;
    }

    fn hand_out(&mut self, text: String, guessed: bool) -> Option<String> {
        let text = if guessed {
            without_repeat(&self.last, &text)
        } else {
            text
        };
        if letters(&text).is_empty() {
            return None;
        }
        self.guessed = guessed;
        self.last = text.clone();
        Some(text)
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

fn shares_start(a: &str, b: &str) -> bool {
    let (a, b) = (letters(a), letters(b));
    let n = a.len().min(b.len()).min(4);
    n > 0 && a[..n] == b[..n]
}

/// Whether two texts are versions of the same speech: most of the shorter
/// one's letter pairs are in the other.
fn same_speech(a: &str, b: &str) -> bool {
    let (a, b) = (letters(a), letters(b));
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    if short.len() < 2 {
        return short == long;
    }
    let found = short
        .windows(2)
        .filter(|pair| long.windows(2).any(|other| other == *pair))
        .count();
    found * 10 >= (short.len() - 1) * 6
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
        let Some(at) = plain
            .windows(tail.len())
            .enumerate()
            .filter(|(_, window)| *window == tail)
            .map(|(i, _)| i + tail.len())
            .filter(|end| end.abs_diff(text_letters.len()) <= slack)
            .min_by_key(|end| end.abs_diff(text_letters.len()))
        else {
            return String::new();
        };
        at
    };
    let start = covered
        .checked_sub(1)
        .and_then(|i| guess_letters.get(i))
        .map_or(0, |(_, end)| *end);
    guess[start..]
        .trim_start_matches(|c: char| !c.is_alphanumeric())
        .to_string()
}

/// Drops words at the start of a guess that were already typed at the end of
/// the text before it.
fn without_repeat(before: &str, text: &str) -> String {
    let (before, indexed) = (letters(before), indexed(text));
    let plain: Vec<char> = indexed.iter().map(|(c, _)| *c).collect();
    let most = before.len().min(plain.len());
    for n in (4..=most).rev() {
        if before[before.len() - n..] == plain[..n] {
            return text[indexed[n - 1].1..]
                .trim_start_matches(|c: char| !c.is_alphanumeric())
                .to_string();
        }
    }
    text.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn some(text: &str) -> Option<String> {
        Some(text.to_string())
    }

    #[test]
    fn the_final_replaces_its_guesses() {
        let mut turns = Turns::default();
        assert_eq!(turns.interim("这个 p r", true), None);
        assert_eq!(turns.interim("这个 PR 我 review", true), None);
        assert_eq!(turns.pending(), "这个 PR 我 review");
        assert_eq!(
            turns.finished("这个 PR 我 review 完了。"),
            some("这个 PR 我 review 完了。")
        );
        assert!(turns.is_idle());
        assert_eq!(turns.flush(), None);
    }

    #[test]
    fn a_missing_final_keeps_the_guess() {
        let start = Instant::now();
        let mut turns = Turns::default();
        turns.interim("明天下午三点开会", true);
        assert_eq!(turns.speech_ended(start), None);
        assert_eq!(turns.overdue(start), None);
        assert_eq!(turns.overdue(start + FINAL_WAIT), some("明天下午三点开会"));
        // The final turning up after all is not typed again.
        assert_eq!(turns.finished("明天下午三点开会。"), None);
        turns.interim("然后吃饭", true);
        assert_eq!(turns.finished("然后吃饭。"), some("然后吃饭。"));
    }

    #[test]
    fn a_final_that_stops_halfway_loses_nothing() {
        let mut turns = Turns::default();
        turns.interim("front left This is the dummy output module.", true);
        assert_eq!(turns.finished("Front left."), some("Front left."));
        assert_eq!(turns.flush(), some("This is the dummy output module."));

        // The same, with more speech after it.
        turns.interim("第一句话说完了我们再来说第二句话好不好", true);
        assert_eq!(turns.finished("第一句话说完了。"), some("第一句话说完了。"));
        assert_eq!(
            turns.interim("今天天气", true),
            some("我们再来说第二句话好不好")
        );
        assert_eq!(turns.finished("今天天气不错。"), some("今天天气不错。"));
    }

    #[test]
    fn the_next_stretch_showing_early_is_not_typed_twice() {
        let mut turns = Turns::default();
        turns.interim("今天就到这里。那我们", true);
        assert_eq!(turns.finished("今天就到这里。"), some("今天就到这里。"));
        assert_eq!(turns.interim("那我们明天见", true), None);
        assert_eq!(turns.finished("那我们明天见。"), some("那我们明天见。"));
        assert_eq!(turns.flush(), None);
    }

    #[test]
    fn two_open_stretches_stay_in_order() {
        let start = Instant::now();
        let mut turns = Turns::default();
        turns.interim("第一句", true);
        turns.speech_ended(start);
        turns.interim("第二句", true);
        assert_eq!(turns.pending(), "第一句第二句");
        assert_eq!(turns.finished("第一句。"), some("第一句。"));
        assert_eq!(turns.pending(), "第二句");
        turns.speech_ended(start);
        turns.interim("第三句", true);
        // The second never gets its final.
        assert_eq!(turns.speech_ended(start), some("第二句"));
        assert_eq!(turns.flush(), some("第三句"));
    }

    #[test]
    fn a_guess_after_the_end_of_speech_is_the_same_stretch() {
        let start = Instant::now();
        let mut turns = Turns::default();
        turns.interim("你好", true);
        turns.speech_ended(start);
        turns.interim("你好世界", false);
        assert_eq!(turns.finished("你好，世界。"), some("你好，世界。"));
        assert_eq!(turns.interim("你好世界", false), None);
        assert!(turns.is_idle());
    }

    #[test]
    fn an_empty_final_keeps_the_guess() {
        let mut turns = Turns::default();
        turns.interim("好的", true);
        assert_eq!(turns.finished(" "), some("好的"));
    }

    #[test]
    fn a_restart_forgets_open_text() {
        let mut turns = Turns::default();
        turns.interim("还没说完", true);
        turns.restart();
        assert_eq!(turns.flush(), None);
    }

    #[test]
    fn spaces_only_between_english() {
        assert_eq!(join("Done.", "Next one"), "Done. Next one");
        assert_eq!(join("说完了。", "Next"), "说完了。Next");
        assert_eq!(join("deadline", "是周五"), "deadline是周五");
        assert_eq!(join("", "Hi"), "Hi");
    }
}
