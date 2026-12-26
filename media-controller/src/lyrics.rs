//! Which line of the lyrics is being sung.

use std::time::Duration;

use media_protocol::LyricLine;

pub(crate) struct Lyrics {
    lines: Vec<LyricLine>,
}

impl Lyrics {
    pub(crate) fn new(lines: Vec<LyricLine>) -> Option<Self> {
        (!lines.is_empty()).then_some(Self { lines })
    }

    /// The number of lines that have begun; the last of them is the current one.
    pub(crate) fn begun(&self, position_us: i64) -> usize {
        self.lines
            .partition_point(|line| i64::from(line.at_ms) * 1000 <= position_us)
    }

    /// The current line, when one has begun, and the ones after it that have words.
    pub(crate) fn around(&self, begun: usize) -> (Option<&str>, impl Iterator<Item = &str>) {
        let current = begun
            .checked_sub(1)
            .and_then(|index| self.lines.get(index))
            .map(|line| line.text.as_str());
        let next = self.lines[begun.min(self.lines.len())..]
            .iter()
            .map(|line| line.text.as_str())
            .filter(|text| !text.is_empty());
        (current, next)
    }

    /// How long after `position_us` the next line begins, in a track of the given length.
    pub(crate) fn next_after(
        &self,
        position_us: i64,
        duration_us: Option<i64>,
    ) -> Option<Duration> {
        let line = self.lines.get(self.begun(position_us))?;
        let at = i64::from(line.at_ms) * 1000;
        // The position stops at the end of the track, so a line after it never begins.
        if duration_us.is_some_and(|duration| duration > 0 && at > duration) {
            return None;
        }
        u64::try_from(at - position_us)
            .ok()
            .map(Duration::from_micros)
    }
}
