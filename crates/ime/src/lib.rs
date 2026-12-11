#![no_std]

//! Pinyin composition for the desktop input method.
//!
//! The composer is a pure state machine: the caller feeds it keys and a syllable
//! table (the generated `gfx::pinyin::ENTRIES`, or any slice of the same shape),
//! and receives an [`Action`] telling it whether to redraw the candidate bar,
//! commit a character, swallow the key, or forward it to the application.
//!
//! Nothing here allocates or reads the clock: the candidate page is a fixed array
//! of codepoints recomputed on every change, so [`Composer::candidates`] is a
//! slice borrow. Every method is total — no key of any kind can panic, since the
//! composition is a fixed buffer of ASCII letters and every index is checked
//! before use.

/// Longest pinyin composition the composer accepts, in bytes.
pub const COMPOSITION_MAX: usize = 16;
/// Candidates offered per page, matching the digit keys `1`..`8`.
pub const CANDIDATES: usize = 8;

/// One key the composer consumes. Letters are lowercase ASCII.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    Letter(u8),
    Backspace,
    /// A digit key; `1`..`8` selects a candidate on the current page.
    Digit(u8),
    Space,
    Enter,
    Escape,
    PageNext,
    PagePrev,
}

/// What the caller should do with a key.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    /// The key changed the composition; redraw the candidate bar.
    Pending,
    /// Commit this character; the composition was cleared.
    Commit(u32),
    /// The key cancelled or did nothing and must not reach the application.
    Consumed,
    /// Not part of composition; forward the key to the application.
    Pass,
}

/// Composition buffer plus the candidate page shown for it.
#[derive(Clone, Copy, Debug)]
pub struct Composer {
    /// Composed letters; only the first `length` bytes are meaningful.
    buffer: [u8; COMPOSITION_MAX],
    length: usize,
    /// Zero-based candidate page.
    page: usize,
    /// Codepoints of the current page, filled by [`Composer::refresh`].
    cache: [u32; CANDIDATES],
    cached: usize,
}

impl Composer {
    /// Empty composer with no candidates.
    pub const fn new() -> Self {
        Self {
            buffer: [0; COMPOSITION_MAX],
            length: 0,
            page: 0,
            cache: [0; CANDIDATES],
            cached: 0,
        }
    }

    /// True while a composition is in progress.
    pub fn active(&self) -> bool {
        self.length > 0
    }

    /// The letters typed so far; empty when idle.
    pub fn composition(&self) -> &str {
        core::str::from_utf8(&self.buffer[..self.length]).unwrap_or("")
    }

    /// Zero-based index of the page on display.
    pub fn page(&self) -> usize {
        self.page
    }

    /// Number of candidate pages for the current composition; zero when the
    /// composition is empty or nothing matches it.
    pub fn pages(&self, table: &[(&str, u32)]) -> usize {
        let matches = Self::matches(&self.buffer[..self.length], table);
        if matches == 0 {
            0
        } else {
            (matches + CANDIDATES - 1) / CANDIDATES
        }
    }

    /// Codepoints of the current page, at most [`CANDIDATES`] of them.
    ///
    /// The slice is the page computed by the most recent [`Composer::feed`], so
    /// pass the table the keys were fed with; the immutable borrow cannot
    /// recompute it here.
    pub fn candidates(&self, _table: &[(&str, u32)]) -> &[u32] {
        &self.cache[..self.cached]
    }

    /// Handles one key. See [`Action`] for the replies.
    pub fn feed(&mut self, key: Key, table: &[(&str, u32)]) -> Action {
        if self.length == 0 {
            // Idle: only a letter starts a composition; everything else belongs
            // to the application.
            return match key {
                Key::Letter(byte) => self.push(byte, table),
                _ => Action::Pass,
            };
        }
        match key {
            Key::Letter(byte) => self.push(byte, table),
            Key::Backspace => {
                self.length -= 1;
                self.page = 0;
                self.refresh(table);
                Action::Pending
            }
            Key::Space => self.commit(0, table),
            Key::Digit(digit) => {
                if !(1..=CANDIDATES as u8).contains(&digit) {
                    return Action::Consumed;
                }
                self.commit(digit as usize - 1, table)
            }
            Key::Enter => self.commit(0, table),
            Key::Escape => {
                self.reset();
                Action::Consumed
            }
            Key::PageNext => {
                if self.page + 1 >= self.pages(table) {
                    Action::Consumed
                } else {
                    self.page += 1;
                    self.refresh(table);
                    Action::Pending
                }
            }
            Key::PagePrev => {
                if self.page == 0 {
                    Action::Consumed
                } else {
                    self.page -= 1;
                    self.refresh(table);
                    Action::Pending
                }
            }
        }
    }

    /// Drops the composition and its candidates.
    pub fn reset(&mut self) {
        self.length = 0;
        self.page = 0;
        self.cache = [0; CANDIDATES];
        self.cached = 0;
    }

    /// Appends one letter; a full composition or a byte that is not a lowercase
    /// ASCII letter is consumed without a change.
    fn push(&mut self, byte: u8, table: &[(&str, u32)]) -> Action {
        if !byte.is_ascii_lowercase() || self.length >= COMPOSITION_MAX {
            return Action::Consumed;
        }
        self.buffer[self.length] = byte;
        self.length += 1;
        self.page = 0;
        self.refresh(table);
        Action::Pending
    }

    /// Commits the candidate at `slot` on the current page, if there is one.
    fn commit(&mut self, slot: usize, table: &[(&str, u32)]) -> Action {
        // Rebuilding here keeps the commit consistent with the table the caller
        // passed, even if it changed after the last keystroke.
        self.refresh(table);
        if slot >= self.cached {
            return Action::Consumed;
        }
        let codepoint = self.cache[slot];
        self.reset();
        Action::Commit(codepoint)
    }

    /// Fills `cache` with the current page of the current composition.
    fn refresh(&mut self, table: &[(&str, u32)]) {
        let mut cache = [0u32; CANDIDATES];
        let mut cached = 0;
        let prefix = &self.buffer[..self.length];
        if !prefix.is_empty() {
            let skip = self.page.saturating_mul(CANDIDATES);
            let mut index = 0;
            for entry in table {
                if !Self::prefix(prefix, entry.0) {
                    continue;
                }
                if index >= skip && cached < CANDIDATES {
                    cache[cached] = entry.1;
                    cached += 1;
                }
                index += 1;
            }
        }
        self.cache = cache;
        self.cached = cached;
    }

    /// True when `syllable` starts with the composed ASCII `prefix`.
    fn prefix(prefix: &[u8], syllable: &str) -> bool {
        let bytes = syllable.as_bytes();
        bytes.len() >= prefix.len() && &bytes[..prefix.len()] == prefix
    }

    /// How many table entries start with `prefix`, in table order.
    fn matches(prefix: &[u8], table: &[(&str, u32)]) -> usize {
        if prefix.is_empty() {
            return 0;
        }
        table
            .iter()
            .filter(|entry| Self::prefix(prefix, entry.0))
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ten `shi` readings so that `shi` has two pages, then three more `sh`
    /// readings and two that share no prefix with any of them.
    const TABLE: &[(&str, u32)] = &[
        ("shi", 0x4E01),
        ("shi", 0x4E03),
        ("shi", 0x4E07),
        ("shi", 0x4E09),
        ("shi", 0x4E0A),
        ("shi", 0x4E0B),
        ("shi", 0x4E0D),
        ("shi", 0x4E0E),
        ("shi", 0x4E14),
        ("shi", 0x4E16),
        ("shui", 0x6C34),
        ("shang", 0x5546),
        ("shan", 0x5C71),
        ("nan", 0x5357),
        ("mie", 0x706D),
    ];

    fn typed(text: &str, table: &[(&str, u32)]) -> Composer {
        let mut composer = Composer::new();
        for byte in text.bytes() {
            composer.feed(Key::Letter(byte), table);
        }
        composer
    }

    #[test]
    fn new_is_idle() {
        let composer = Composer::new();
        assert!(!composer.active());
        assert_eq!(composer.composition(), "");
        assert_eq!(composer.page(), 0);
        assert!(composer.candidates(TABLE).is_empty());
        assert_eq!(composer.pages(TABLE), 0);
    }

    #[test]
    fn letter_starts_composition() {
        let mut composer = Composer::new();
        assert_eq!(composer.feed(Key::Letter(b's'), TABLE), Action::Pending);
        assert!(composer.active());
        assert_eq!(composer.composition(), "s");
        assert_eq!(composer.feed(Key::Letter(b'h'), TABLE), Action::Pending);
        assert_eq!(composer.composition(), "sh");
    }

    #[test]
    fn prefix_matches_in_table_order() {
        let composer = typed("sh", TABLE);
        assert_eq!(composer.composition(), "sh");
        assert_eq!(
            composer.candidates(TABLE),
            &[
                0x4E01, 0x4E03, 0x4E07, 0x4E09, 0x4E0A, 0x4E0B, 0x4E0D, 0x4E0E
            ]
        );
        // Thirteen `sh` readings in total, so two pages.
        assert_eq!(composer.pages(TABLE), 2);
    }

    #[test]
    fn narrower_prefix_drops_candidates() {
        let composer = typed("shi", TABLE);
        assert_eq!(composer.candidates(TABLE).len(), CANDIDATES);
        let mut composer = typed("shiu", TABLE);
        assert_eq!(composer.composition(), "shiu");
        assert!(composer.candidates(TABLE).is_empty());
        assert_eq!(composer.pages(TABLE), 0);
        assert_eq!(composer.feed(Key::Space, TABLE), Action::Consumed);
    }

    #[test]
    fn paging_covers_more_than_eight_matches() {
        let mut composer = typed("shi", TABLE);
        assert_eq!(composer.pages(TABLE), 2);
        assert_eq!(composer.page(), 0);
        assert_eq!(composer.feed(Key::PageNext, TABLE), Action::Pending);
        assert_eq!(composer.page(), 1);
        assert_eq!(composer.candidates(TABLE), &[0x4E14, 0x4E16]);
        // Last page: there is nowhere to go, and the key is not forwarded.
        assert_eq!(composer.feed(Key::PageNext, TABLE), Action::Consumed);
        assert_eq!(composer.page(), 1);
        assert_eq!(composer.feed(Key::PagePrev, TABLE), Action::Pending);
        assert_eq!(composer.page(), 0);
        assert_eq!(composer.feed(Key::PagePrev, TABLE), Action::Consumed);
    }

    #[test]
    fn digit_selects_on_the_second_page() {
        let mut composer = typed("shi", TABLE);
        assert_eq!(composer.feed(Key::PageNext, TABLE), Action::Pending);
        assert_eq!(composer.feed(Key::Digit(2), TABLE), Action::Commit(0x4E16));
        assert!(!composer.active());
        assert_eq!(composer.composition(), "");
        assert!(composer.candidates(TABLE).is_empty());
    }

    #[test]
    fn digit_past_the_page_is_consumed() {
        let mut composer = typed("shi", TABLE);
        assert_eq!(composer.feed(Key::Digit(0), TABLE), Action::Consumed);
        assert_eq!(composer.feed(Key::Digit(9), TABLE), Action::Consumed);
        assert_eq!(composer.feed(Key::Digit(255), TABLE), Action::Consumed);
        assert!(composer.active());
        composer.feed(Key::PageNext, TABLE);
        // Only two candidates on this page, so the third digit has nothing.
        assert_eq!(composer.feed(Key::Digit(3), TABLE), Action::Consumed);
        assert!(composer.active());
    }

    #[test]
    fn space_commits_the_first_candidate() {
        let mut composer = typed("shi", TABLE);
        assert_eq!(composer.feed(Key::Space, TABLE), Action::Commit(0x4E01));
        assert_eq!(composer.composition(), "");
        assert_eq!(composer.page(), 0);
    }

    #[test]
    fn enter_commits_the_first_candidate() {
        let mut composer = typed("nan", TABLE);
        assert_eq!(composer.composition(), "nan");
        assert_eq!(composer.feed(Key::Enter, TABLE), Action::Commit(0x5357));
        assert!(!composer.active());
    }

    #[test]
    fn escape_cancels_the_composition() {
        let mut composer = typed("shi", TABLE);
        assert_eq!(composer.feed(Key::Escape, TABLE), Action::Consumed);
        assert!(!composer.active());
        assert_eq!(composer.composition(), "");
        assert!(composer.candidates(TABLE).is_empty());
    }

    #[test]
    fn escape_while_idle_passes() {
        let mut composer = Composer::new();
        assert_eq!(composer.feed(Key::Escape, TABLE), Action::Pass);
        assert!(!composer.active());
    }

    #[test]
    fn backspace_shortens_the_composition() {
        let mut composer = typed("shui", TABLE);
        assert_eq!(composer.feed(Key::Backspace, TABLE), Action::Pending);
        assert_eq!(composer.composition(), "shu");
        assert_eq!(composer.feed(Key::Backspace, TABLE), Action::Pending);
        assert_eq!(composer.composition(), "sh");
        assert_eq!(composer.page(), 0);
        assert_eq!(composer.candidates(TABLE).len(), CANDIDATES);
    }

    #[test]
    fn backspace_on_empty_composition_passes() {
        let mut composer = Composer::new();
        assert_eq!(composer.feed(Key::Backspace, TABLE), Action::Pass);
        assert_eq!(composer.composition(), "");
    }

    #[test]
    fn non_letter_keys_pass_while_idle() {
        let mut composer = Composer::new();
        for key in [
            Key::Space,
            Key::Enter,
            Key::Digit(1),
            Key::PageNext,
            Key::PagePrev,
        ] {
            assert_eq!(composer.feed(key, TABLE), Action::Pass);
            assert!(!composer.active());
        }
    }

    #[test]
    fn composition_overflow_is_consumed_without_change() {
        let mut composer = Composer::new();
        for _ in 0..COMPOSITION_MAX {
            assert_eq!(composer.feed(Key::Letter(b'a'), TABLE), Action::Pending);
        }
        assert_eq!(composer.composition().len(), COMPOSITION_MAX);
        assert_eq!(composer.feed(Key::Letter(b'b'), TABLE), Action::Consumed);
        assert_eq!(composer.composition().len(), COMPOSITION_MAX);
        assert_eq!(composer.composition(), "aaaaaaaaaaaaaaaa");
    }

    #[test]
    fn bytes_that_are_not_lowercase_letters_are_consumed() {
        let mut composer = Composer::new();
        assert_eq!(composer.feed(Key::Letter(b'A'), TABLE), Action::Consumed);
        assert_eq!(composer.feed(Key::Letter(b'1'), TABLE), Action::Consumed);
        assert_eq!(composer.feed(Key::Letter(0x00), TABLE), Action::Consumed);
        assert!(!composer.active());
        composer.feed(Key::Letter(b's'), TABLE);
        assert_eq!(composer.feed(Key::Letter(b'!'), TABLE), Action::Consumed);
        assert_eq!(composer.composition(), "s");
    }

    #[test]
    fn reset_clears_everything() {
        let mut composer = typed("shi", TABLE);
        assert_eq!(composer.feed(Key::PageNext, TABLE), Action::Pending);
        assert_eq!(composer.page(), 1);
        composer.reset();
        assert!(!composer.active());
        assert_eq!(composer.composition(), "");
        assert_eq!(composer.page(), 0);
        assert!(composer.candidates(TABLE).is_empty());
        assert_eq!(composer.pages(TABLE), 0);
    }

    #[test]
    fn empty_composition_has_no_candidates() {
        let composer = Composer::new();
        assert_eq!(composer.candidates(TABLE).len(), 0);
        assert!(composer.candidates(&[]).is_empty());
    }

    #[test]
    fn empty_table_offers_nothing() {
        let empty: &[(&str, u32)] = &[];
        let mut composer = Composer::new();
        assert_eq!(composer.feed(Key::Letter(b's'), empty), Action::Pending);
        assert!(composer.candidates(empty).is_empty());
        assert_eq!(composer.feed(Key::Space, empty), Action::Consumed);
        assert_eq!(composer.feed(Key::Enter, empty), Action::Consumed);
        assert_eq!(composer.feed(Key::PageNext, empty), Action::Consumed);
        assert_eq!(composer.feed(Key::Escape, empty), Action::Consumed);
        assert!(!composer.active());
    }

    #[test]
    fn every_key_is_total() {
        let keys = [
            Key::Letter(b'z'),
            Key::Letter(0xFF),
            Key::Backspace,
            Key::Digit(0),
            Key::Digit(1),
            Key::Digit(8),
            Key::Digit(9),
            Key::Digit(255),
            Key::Space,
            Key::Enter,
            Key::Escape,
            Key::PageNext,
            Key::PagePrev,
        ];
        // Idle: nothing but a letter starts a composition.
        let mut composer = Composer::new();
        for key in keys {
            composer.feed(key, TABLE);
        }
        // Composing: every key must be handled, and repeated paging must stay
        // inside the page range.
        let mut composer = typed("sh", TABLE);
        for _ in 0..4 {
            for key in keys {
                composer.feed(key, TABLE);
                assert!(composer.page() < composer.pages(TABLE).max(1));
            }
        }
        // Longer than the buffer: the sixteenth letter fills it, the rest are
        // swallowed.
        let mut composer = Composer::new();
        for _ in 0..COMPOSITION_MAX + 4 {
            composer.feed(Key::Letter(b'a'), TABLE);
            assert!(composer.composition().len() <= COMPOSITION_MAX);
        }
    }
}
