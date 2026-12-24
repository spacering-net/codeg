//! The audio of an utterance that is not recognised for good yet: where the
//! speech in it is, and where a piece can be cut off.
//!
//! Positions count samples from the start of the utterance.

use std::ops::Range;

use codeg_protocol::speech::SAMPLE_RATE;

/// Samples per probability of the voice activity model.
pub const FRAME: usize = 512;

const fn ms(ms: u64) -> u64 {
    ms * SAMPLE_RATE as u64 / 1000
}

/// Kept around speech: the detector is late to hear a soft beginning, and
/// words die away.
const PAD: u64 = ms(450);
/// Shorter sounds are clicks, not speech.
const MIN_SPEECH: u64 = ms(250);
/// Silence within a word is shorter than this.
const MIN_GAP: u64 = ms(100);
/// A pause that likely ends a phrase.
const PAUSE: u64 = ms(500);
/// Silero's own thresholds: speech begins at the first and goes on until the
/// probability falls under the second.
const BEGINS: f32 = 0.5;
const GOES_ON: f32 = 0.35;

/// How long pieces get, in samples of speech and the padding around it.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// From here on, cut at a pause.
    pub pause: u64,
    /// From here on, cut anyway.
    pub anyway: u64,
}

/// Audio to recognise in one go: the speech, without the long silences.
#[derive(Debug, Clone, PartialEq)]
pub struct Piece {
    /// Where in the utterance it is from; the same ranges are the same audio.
    pub ranges: Vec<Range<u64>>,
    pub pcm: Vec<f32>,
}

/// A stretch of speech still going on.
#[derive(Debug, Clone, Copy)]
struct Open {
    start: u64,
    heard_to: u64,
    /// The rest of speech that was cut: speech however short.
    sure: bool,
}

impl Open {
    fn is_speech(&self) -> bool {
        self.sure || self.heard_to - self.start >= MIN_SPEECH
    }
}

#[derive(Debug, Default)]
pub struct Pending {
    /// Position of `pcm[0]`.
    base: u64,
    pcm: Vec<f32>,
    frames: u64,
    speech: Vec<Range<u64>>,
    open: Option<Open>,
    /// No voice activity model: all of it may be speech.
    blind: bool,
}

impl Pending {
    pub fn new(blind: bool) -> Self {
        Self {
            blind,
            ..Self::default()
        }
    }

    /// The voice activity model failed: from now on, go without.
    pub fn go_blind(&mut self) {
        self.blind = true;
        self.speech.clear();
        self.open = None;
    }

    /// More audio, and the speech probabilities of the frames it completed.
    pub fn push(&mut self, pcm: &[f32], speech: &[f32]) {
        self.pcm.extend_from_slice(pcm);
        if self.blind {
            return;
        }
        for &probability in speech {
            let start = self.frames * FRAME as u64;
            let end = start + FRAME as u64;
            self.frames += 1;
            match &mut self.open {
                None if probability >= BEGINS => {
                    self.open = Some(Open {
                        start,
                        heard_to: end,
                        sure: false,
                    })
                }
                Some(open) if probability >= GOES_ON => open.heard_to = end,
                Some(open) if end - open.heard_to >= MIN_GAP => {
                    if open.is_speech() {
                        self.speech.push(open.start..open.heard_to);
                    }
                    self.open = None;
                }
                _ => {}
            }
        }
        if self.speech.is_empty() && self.open.is_none() {
            self.forget_before(self.end().saturating_sub(PAD));
        }
    }

    fn end(&self) -> u64 {
        self.base + self.pcm.len() as u64
    }

    fn forget_before(&mut self, position: u64) {
        let position = position.clamp(self.base, self.end());
        self.pcm.drain(..(position - self.base) as usize);
        self.base = position;
    }

    fn all_speech(&self) -> Vec<Range<u64>> {
        let open = self.open.filter(Open::is_speech);
        let open = open.map(|open| open.start..open.heard_to.min(self.end()));
        self.speech.iter().cloned().chain(open).collect()
    }

    /// Everything so far, if there is speech in it.
    pub fn peek(&self) -> Option<Piece> {
        self.piece(self.end())
    }

    fn piece(&self, end: u64) -> Option<Piece> {
        let mut ranges: Vec<Range<u64>> = Vec::new();
        if self.blind {
            if end - self.base >= MIN_SPEECH {
                ranges.push(self.base..end);
            }
        } else {
            for speech in self.all_speech() {
                if speech.start >= end {
                    break;
                }
                let start = speech.start.saturating_sub(PAD).max(self.base);
                let stop = (speech.end + PAD).min(end);
                match ranges.last_mut() {
                    Some(last) if start <= last.end => last.end = stop,
                    _ => ranges.push(start..stop),
                }
            }
        }
        ranges.retain(|range| !range.is_empty());
        if ranges.is_empty() {
            return None;
        }
        let pcm = ranges
            .iter()
            .flat_map(|range| &self.pcm[self.index(range.start)..self.index(range.end)])
            .copied()
            .collect();
        Some(Piece { ranges, pcm })
    }

    fn index(&self, position: u64) -> usize {
        (position - self.base) as usize
    }

    /// Cut off the next piece, once there is enough for one. Audio that came
    /// at once is cut where it would have been cut while it came in.
    pub fn take_cut(&mut self, limits: Limits) -> Option<Piece> {
        let cut = if self.blind {
            self.blind_cut(limits)
        } else {
            self.cut(limits)
        }?;
        let piece = self.piece(cut);
        let mut rest = Vec::new();
        for speech in &self.speech {
            if speech.end > cut {
                rest.push(speech.start.max(cut)..speech.end);
            }
        }
        self.speech = rest;
        if let Some(open) = &mut self.open {
            if open.start < cut {
                open.start = cut;
                open.heard_to = open.heard_to.max(cut);
                open.sure = true;
            }
        }
        self.forget_before(cut);
        piece
    }

    fn blind_cut(&self, limits: Limits) -> Option<u64> {
        let end = self.base + limits.anyway;
        (self.end() >= end).then(|| self.quietest_in(self.base + limits.pause / 2..end))
    }

    /// Where to cut, by preference: the longest pause in the later half of a
    /// full piece; the first one after that; at the latest limit, the longest
    /// gap between words; and in speech without any, its quietest place.
    fn cut(&self, limits: Limits) -> Option<u64> {
        struct Gap {
            /// Length of the piece that ends here.
            length: u64,
            end: u64,
            gap: u64,
        }
        let from = limits.pause / 2;
        let speech = self.all_speech();
        let mut gaps = Vec::new();
        let mut length = 0;
        let mut start = self.base;
        for (i, stretch) in speech.iter().enumerate() {
            let last = length;
            let before = length + (stretch.start - start).min(if i == 0 { PAD } else { 2 * PAD });
            length = before + (stretch.end - stretch.start);
            if length >= limits.anyway && last < from {
                // One stretch reaches from the first place to cut to the last.
                let at = |length: u64| stretch.start + length.saturating_sub(before);
                return Some(self.quietest_in(at(from)..at(limits.anyway)));
            }
            let next = match (speech.get(i + 1), &self.open) {
                (Some(next), _) => next.start,
                (None, Some(open)) => open.start.max(stretch.end),
                (None, None) => self.end(),
            };
            gaps.push(Gap {
                length,
                end: stretch.end,
                gap: next - stretch.end,
            });
            start = stretch.end;
        }

        let longest = |lengths: std::ops::RangeInclusive<u64>, at_least: u64| {
            gaps.iter()
                .filter(|gap| lengths.contains(&gap.length) && gap.gap >= at_least)
                .max_by_key(|gap| gap.gap)
        };
        let mut found = None;
        if length >= limits.pause {
            found = longest(from..=limits.pause, PAUSE).or_else(|| {
                gaps.iter().find(|gap| {
                    gap.gap >= PAUSE && (limits.pause..=limits.anyway).contains(&gap.length)
                })
            });
        }
        if found.is_none() && length >= limits.anyway {
            found = longest(from..=limits.anyway, 1);
        }
        // Half of what makes a pause to either side: how long this one gets
        // may not be known yet.
        found.map(|gap| gap.end + gap.gap.min(PAUSE) / 2)
    }

    fn quietest_in(&self, range: Range<u64>) -> u64 {
        let range = self.index(range.start)..self.index(range.end.min(self.end()));
        self.base + quietest(&self.pcm, range) as u64
    }
}

/// The middle of the quietest fifth of a second in `range`.
pub fn quietest(pcm: &[f32], range: Range<usize>) -> usize {
    const WINDOW: usize = ms(200) as usize;
    const STEP: usize = ms(20) as usize;
    if range.len() <= WINDOW {
        return range.start + range.len() / 2;
    }
    let loudness = |start: usize| -> f32 { pcm[start..start + WINDOW].iter().map(|s| s * s).sum() };
    let quiet = (range.start..=range.end - WINDOW)
        .step_by(STEP)
        .map(|start| (start, loudness(start)))
        .min_by(|a, b| a.1.total_cmp(&b.1));
    quiet.map_or(range.start, |(start, _)| start + WINDOW / 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: Limits = Limits {
        pause: 30 * SAMPLE_RATE as u64,
        anyway: 40 * SAMPLE_RATE as u64,
    };

    /// Frames of speech and silence, by turns, starting with speech. Speech
    /// is loud and silence is not.
    fn script(frames: &[usize]) -> (Vec<f32>, Vec<f32>) {
        let (mut pcm, mut speech) = (Vec::new(), Vec::new());
        for (i, &n) in frames.iter().enumerate() {
            let (sample, probability) = if i % 2 == 0 { (0.5, 0.9) } else { (0.0, 0.01) };
            pcm.extend(std::iter::repeat_n(sample, n * FRAME));
            speech.extend(std::iter::repeat_n(probability, n));
        }
        (pcm, speech)
    }

    fn heard(frames: &[usize]) -> Pending {
        let (pcm, speech) = script(frames);
        let mut pending = Pending::new(false);
        pending.push(&pcm, &speech);
        pending
    }

    fn frames(n: usize) -> u64 {
        (n * FRAME) as u64
    }

    /// Frames in so many seconds.
    fn s(seconds: f64) -> usize {
        (seconds * SAMPLE_RATE as f64 / FRAME as f64) as usize
    }

    #[test]
    fn silence_and_clicks_are_nothing_to_recognise() {
        assert_eq!(heard(&[0, 100]).peek(), None);
        assert_eq!(heard(&[0, 50, 6, 50]).peek(), None);
        // And are not kept.
        assert_eq!(heard(&[0, 1000]).pcm.len() as u64, PAD);
    }

    #[test]
    fn speech_keeps_what_is_around_it_and_loses_long_silences() {
        let mut pending = heard(&[0, 100, 20, 100, 20, 100]);
        let piece = pending.peek().unwrap();
        let first = frames(100) - PAD..frames(120) + PAD;
        let second = frames(220) - PAD..frames(240) + PAD;
        assert_eq!(piece.ranges, vec![first.clone(), second]);
        assert_eq!(piece.pcm.len() as u64, 2 * frames(20) + 4 * PAD);
        // More silence changes nothing: no need to recognise it again.
        pending.push(&[0.0; FRAME], &[0.0]);
        assert_eq!(pending.peek().unwrap(), piece);

        // A short one is kept whole, and speech goes to the very end.
        let ranges = heard(&[0, 100, 20, 10, 20]).peek().unwrap().ranges;
        assert_eq!(ranges, vec![first.start..frames(150)]);
    }

    #[test]
    fn nothing_is_cut_before_there_is_a_full_piece() {
        assert_eq!(heard(&[s(14.0), 30, s(15.0)]).take_cut(LIMITS), None);
    }

    #[test]
    fn a_full_piece_ends_at_its_longest_late_pause() {
        // Pauses after 5, 17 and 24 seconds; the second is the longest late.
        let shape = [s(5.0), 60, s(11.0), 40, s(6.0), 20, s(8.0)];
        let mut pending = heard(&shape);
        let piece = pending.take_cut(LIMITS).unwrap();
        let end = frames(shape[..3].iter().sum());
        assert_eq!(piece.ranges.last().unwrap().end, end + PAUSE / 2);
        // The rest starts with the pause and none of it is lost.
        let next = frames(shape[..4].iter().sum());
        assert_eq!(pending.peek().unwrap().ranges[0].start, next - PAD);
        assert_eq!(pending.take_cut(LIMITS), None);
    }

    #[test]
    fn it_is_the_same_cut_however_the_audio_arrives() {
        let shape = [
            s(9.0),
            18,
            s(12.0),
            25,
            s(13.0),
            8,
            s(18.0),
            7,
            s(8.0),
            40,
            s(31.0),
            20,
            s(5.0),
        ];
        let (pcm, speech) = script(&shape);
        let cut = |chunk: usize| {
            let mut pending = Pending::new(false);
            let mut pieces = Vec::new();
            for (pcm, speech) in pcm.chunks(chunk * FRAME).zip(speech.chunks(chunk)) {
                pending.push(pcm, speech);
                while let Some(piece) = pending.take_cut(LIMITS) {
                    pieces.push(piece.ranges);
                }
            }
            pieces.push(pending.peek().unwrap().ranges);
            pieces
        };
        let at_once = cut(speech.len());
        assert!(at_once.len() >= 3);
        assert_eq!(cut(1), at_once);
        assert_eq!(cut(31), at_once);
    }

    #[test]
    fn without_a_pause_it_waits_and_takes_a_gap_between_words() {
        let mut pending = heard(&[s(20.0), 5, s(15.0)]);
        assert_eq!(pending.take_cut(LIMITS), None);
        let (pcm, speech) = script(&[s(10.0)]);
        pending.push(&pcm, &speech);
        let piece = pending.take_cut(LIMITS).unwrap();
        let end = frames(s(20.0)) + frames(5) / 2;
        assert_eq!(piece.ranges, vec![0..end]);
        // Two halves of one gap: nothing twice, nothing lost.
        assert_eq!(pending.peek().unwrap().ranges[0].start, end);
    }

    #[test]
    fn speech_without_gaps_is_cut_where_it_is_quietest() {
        let (mut pcm, speech) = script(&[s(45.0)]);
        let quiet = 33 * SAMPLE_RATE;
        pcm[quiet..quiet + SAMPLE_RATE / 4].fill(0.1);
        let mut pending = Pending::new(false);
        pending.push(&pcm, &speech);
        let piece = pending.take_cut(LIMITS).unwrap();
        let end = piece.ranges[0].end as usize;
        assert!((quiet..quiet + SAMPLE_RATE / 4).contains(&end), "{end}");
        assert_eq!(pending.peek().unwrap().ranges[0].start, end as u64);

        // Blind, the same.
        let mut pending = Pending::new(true);
        pending.push(&pcm, &[]);
        assert_eq!(pending.take_cut(LIMITS).unwrap(), piece);
        assert_eq!(pending.take_cut(LIMITS), None);
    }

    #[test]
    fn a_blink_is_nothing_to_recognise_even_blind() {
        let mut pending = Pending::new(true);
        pending.push(&[0.5; 100], &[]);
        assert_eq!(pending.peek(), None);
    }

    #[test]
    fn going_blind_keeps_all_that_is_pending() {
        let mut pending = heard(&[20, 50, 20]);
        pending.go_blind();
        assert_eq!(pending.peek().unwrap().ranges, vec![0..frames(90)]);
    }
}
