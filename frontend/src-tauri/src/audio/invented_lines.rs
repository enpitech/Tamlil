//! Tamlil: whisper fills near-silence with stock phrases from its training data
//! ("thank you very much" over twenty seconds of room noise). Such a line is
//! recognisable without a phrase list: hardly any words for a long clip, and the
//! engine itself is unsure. A short, quick "thank you" is left alone, it may be real.

/// Whether whole lines may be dropped as made up, here and in the whisper engine's own
/// output cleaning. Off for now: whisper's "confidence" in this app is only the length of
/// the text, so every short sentence looks unsure and real ones were at risk. Turn on
/// again once the engine reports real token probabilities.
pub const DROP_LINES: bool = false;

/// Clips shorter than this are never judged.
const MIN_SECONDS: f64 = 4.0;
const MAX_CONFIDENCE: f32 = 0.5;
/// Conversation runs at two to three words per second, padding included.
const MIN_WORDS_PER_SECOND: f64 = 0.4;

/// Whether to drop `text` as made up.
pub fn is_invented(text: &str, confidence: Option<f32>, seconds: f64) -> bool {
    DROP_LINES && looks_invented(text, confidence, seconds)
}

/// Whether `text` is most likely made up. Engines without a confidence are trusted.
fn looks_invented(text: &str, confidence: Option<f32>, seconds: f64) -> bool {
    let words = text.split_whitespace().filter(|w| w.chars().any(char::is_alphanumeric)).count();
    confidence.is_some_and(|c| c < MAX_CONFIDENCE) && seconds >= MIN_SECONDS && (words as f64) < seconds * MIN_WORDS_PER_SECOND
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stock_phrases_over_near_silence_are_invented_and_speech_is_not() {
        // From a real recording
        assert!(looks_invented("תודה רבה.", Some(0.27), 22.8));
        assert!(looks_invented("מה?", Some(0.16), 6.0));
        assert!(looks_invented(",", Some(0.11), 14.6));
        // Real short lines and slow but confident ones
        assert!(!looks_invented("תודה רבה", Some(0.26), 1.4));
        assert!(!looks_invented("כן", Some(0.9), 6.0));
        assert!(!looks_invented("אמרו לנו את העניין לעשות share הוא נתקע", Some(0.4), 5.0));
        assert!(!looks_invented("תודה", None, 20.0));
    }
}
