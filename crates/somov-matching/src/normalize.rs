//! Text normalization and structural parsing for titles and artists.
//!
//! The normalization pipeline is locale-independent: NFKC compatibility
//! normalization, Unicode lowercasing, a small Latin compatibility map, then
//! NFKD with combining-mark removal only for Latin base characters. Original
//! query/candidate strings are never modified.
//!
//! Titles are split into a base key, an edition signature, and featured
//! credits. Artists are split into a full key, a primary key, credit segments,
//! and featured credits. The parser is deliberately conservative: unknown
//! trailing descriptors are identity-bearing rather than silently ignored.

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

/// Maximum normalized key length. Inputs are already bounded by `somov-core`;
/// this guards against Unicode compatibility expansion.
pub const MAX_NORMALIZED_LEN: usize = 1_024;

const MAX_TRAILING_GROUPS: usize = 8;

/// Normalizes text into a comparison key.
///
/// Returns an empty string when the normalized result exceeds
/// [`MAX_NORMALIZED_LEN`]; callers treat an empty key as unmatchable.
#[must_use]
pub fn normalize_text(input: &str) -> String {
    let prepared = prepare_for_parse(input);
    let mut out = String::with_capacity(prepared.len());
    let mut previous_was_space = true;
    let mut previous_base_latin = false;

    for character in prepared.nfkd() {
        if is_combining_mark(character) {
            if previous_base_latin {
                continue;
            }
            if !out.is_empty() {
                out.push(character);
            }
            continue;
        }

        if character == '\'' {
            continue;
        }
        if character == '&' {
            if !out.is_empty() && !previous_was_space {
                out.push(' ');
            }
            out.push_str("and");
            out.push(' ');
            previous_was_space = true;
            previous_base_latin = false;
            continue;
        }

        if character.is_alphanumeric() {
            out.push(character);
            previous_was_space = false;
            previous_base_latin = is_latin_letter(character);
        } else if previous_was_space || out.is_empty() {
            previous_base_latin = false;
        } else {
            out.push(' ');
            previous_was_space = true;
            previous_base_latin = false;
        }
    }

    let normalized = out.trim().to_owned();
    if normalized.chars().count() > MAX_NORMALIZED_LEN {
        String::new()
    } else {
        normalized
    }
}

/// A canonical edition descriptor.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct EditionSignature {
    /// Sorted, unique canonical tokens.
    pub tokens: Vec<String>,
}

impl EditionSignature {
    /// Returns true when no edition descriptor is present.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }

    fn push(&mut self, token: String) {
        if !token.is_empty() && !self.tokens.contains(&token) {
            self.tokens.push(token);
        }
    }

    fn finish(mut self) -> Self {
        self.tokens.sort();
        self.tokens.dedup();
        self
    }
}

/// A parsed title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedTitle {
    /// Normalized base title, excluding recognized edition/featured suffixes.
    pub base_key: String,
    /// Identity-bearing edition descriptors.
    pub edition: EditionSignature,
    /// Normalized featured credits, sorted and deduplicated.
    pub featured: Vec<String>,
}

impl ParsedTitle {
    /// Parses a title into base, edition, and featured credits.
    #[must_use]
    pub fn parse(input: &str) -> Self {
        let mut remaining = collapse_space(&prepare_for_parse(input));
        let mut edition = EditionSignature::default();
        let mut featured = Vec::new();

        for _ in 0..MAX_TRAILING_GROUPS {
            if let Some((before, inner)) = take_trailing_group(&remaining) {
                apply_group(&inner, &mut edition, &mut featured);
                remaining = collapse_space(&before);
                continue;
            }
            if let Some((before, descriptor)) = take_trailing_dash(&remaining)
                && is_known_dash_descriptor(&descriptor)
            {
                let (descriptor, dash_featured) = split_featured(&descriptor);
                featured.extend(dash_featured);
                apply_descriptor_text(&descriptor, &mut edition);
                remaining = collapse_space(&before);
                continue;
            }
            break;
        }

        let (base, trailing_featured) = split_featured(&remaining);
        featured.extend(trailing_featured);

        Self {
            base_key: normalize_text(&base),
            edition: edition.finish(),
            featured: normalize_credit_list(featured),
        }
    }
}

fn apply_group(inner: &str, edition: &mut EditionSignature, featured: &mut Vec<String>) {
    let (descriptor, group_featured) = split_featured(inner);
    featured.extend(group_featured);
    if descriptor.starts_with("with ") {
        featured.extend(split_credit_list(descriptor.trim_start_matches("with ")));
    } else {
        apply_descriptor_text(&descriptor, edition);
    }
}

fn apply_descriptor_text(descriptor: &str, edition: &mut EditionSignature) {
    for part in descriptor.split(" - ") {
        match classify_descriptor(part) {
            Descriptor::Standard => {}
            Descriptor::Token(token) => edition.push(token),
        }
    }
}

/// A parsed artist credit line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedArtist {
    /// Normalized full artist line.
    pub key: String,
    /// Normalized portion before an explicit featured segment.
    pub primary_key: String,
    /// Sorted, unique credit segments (including featured credits).
    pub credits: Vec<String>,
    /// Sorted, unique explicitly featured credits.
    pub featured: Vec<String>,
}

impl ParsedArtist {
    /// Parses an artist display line.
    #[must_use]
    pub fn parse(input: &str) -> Self {
        let prepared = collapse_space(&prepare_for_parse(input));
        let (primary_raw, featured_raw) = split_featured(&prepared);
        let mut credits = split_artist_credits(&primary_raw);
        let featured = normalize_credit_list(featured_raw);
        credits.extend(featured.iter().cloned());
        credits = normalize_credit_list(credits);

        Self {
            key: normalize_text(&prepared),
            primary_key: normalize_text(&primary_raw),
            credits,
            featured,
        }
    }
}

fn prepare_for_parse(input: &str) -> String {
    let lowered: String = input.nfkc().flat_map(char::to_lowercase).collect();
    let mut prepared = String::with_capacity(lowered.len());

    for character in lowered.chars() {
        match character {
            '\u{00DF}' => prepared.push_str("ss"),
            '\u{00E6}' => prepared.push_str("ae"),
            '\u{0153}' => prepared.push_str("oe"),
            '\u{00F8}' => prepared.push('o'),
            '\u{0111}' | '\u{00F0}' => prepared.push('d'),
            '\u{0142}' => prepared.push('l'),
            '\u{00FE}' => prepared.push_str("th"),
            '\u{0131}' => prepared.push('i'),
            '\u{2018}' | '\u{2019}' | '\u{201B}' => prepared.push('\''),
            '\u{201C}' | '\u{201D}' | '\u{201E}' => prepared.push('"'),
            '\u{2013}' | '\u{2014}' | '\u{2015}' | '\u{2212}' => prepared.push('-'),
            '\u{2026}' | '\u{00A0}' | '\u{2007}' | '\u{202F}' => prepared.push(' '),
            '\u{200B}'..='\u{200D}' | '\u{FEFF}' | '\u{00AD}' => {}
            control if control.is_control() => prepared.push(' '),
            other => prepared.push(other),
        }
    }

    collapse_space(&prepared)
}

fn collapse_space(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_latin_letter(character: char) -> bool {
    character.is_ascii_alphabetic()
        || matches!(
            character,
            '\u{00C0}'..='\u{024F}'
                | '\u{1E00}'..='\u{1EFF}'
                | '\u{2C60}'..='\u{2C7F}'
                | '\u{A720}'..='\u{A7FF}'
        )
}

fn take_trailing_group(value: &str) -> Option<(String, String)> {
    let trimmed = value.trim_end();
    let closing = trimmed.chars().last()?;
    let opening = match closing {
        ')' => '(',
        ']' => '[',
        _ => return None,
    };
    let closing_len = closing.len_utf8();
    let mut depth = 0_u32;

    for (index, character) in trimmed.char_indices().rev() {
        if character == closing {
            depth = depth.saturating_add(1);
        } else if character == opening {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                let inner_start = index + opening.len_utf8();
                let inner_end = trimmed.len().checked_sub(closing_len)?;
                if inner_start >= inner_end {
                    return None;
                }
                let before = trimmed[..index].trim_end();
                let inner = &trimmed[inner_start..inner_end];
                if before.is_empty() || inner.trim().is_empty() {
                    return None;
                }
                return Some((before.to_owned(), inner.trim().to_owned()));
            }
        }
    }
    None
}

fn take_trailing_dash(value: &str) -> Option<(String, String)> {
    let index = value.rfind(" - ")?;
    let before = value[..index].trim_end();
    let descriptor = value[index + 3..].trim();
    if before.is_empty() || descriptor.is_empty() {
        return None;
    }
    Some((before.to_owned(), descriptor.to_owned()))
}

fn split_featured(value: &str) -> (String, Vec<String>) {
    const MARKERS: [&str; 5] = [" feat. ", " feat ", " ft. ", " ft ", " featuring "];
    let padded = format!(" {} ", value.trim());
    let mut found: Option<(usize, usize)> = None;
    for marker in MARKERS {
        if let Some(index) = padded.find(marker)
            && found.is_none_or(|(current, _)| index < current)
        {
            found = Some((index, marker.len()));
        }
    }

    let Some((index, marker_len)) = found else {
        return (value.trim().to_owned(), Vec::new());
    };
    let (base, featured) = if index == 0 {
        ("", padded[marker_len..].trim())
    } else {
        (
            padded[1..index].trim_end(),
            padded[index + marker_len..].trim(),
        )
    };

    (
        base.to_owned(),
        normalize_credit_list(split_credit_list(featured)),
    )
}

fn split_artist_credits(value: &str) -> Vec<String> {
    let value = value.replace(" and ", ",");
    let mut credits = Vec::new();
    let mut current = String::new();
    for character in value.chars() {
        if matches!(character, ',' | ';' | '&' | '+') {
            let credit = current.trim();
            if !credit.is_empty() {
                credits.push(credit.to_owned());
            }
            current.clear();
        } else {
            current.push(character);
        }
    }
    let credit = current.trim();
    if !credit.is_empty() {
        credits.push(credit.to_owned());
    }
    credits
        .into_iter()
        .map(|credit| normalize_text(&credit))
        .filter(|credit| !credit.is_empty())
        .collect()
}

fn split_credit_list(value: &str) -> Vec<String> {
    let with_separators = value.replace(" and ", ",");
    split_artist_credits(&with_separators)
}

fn normalize_credit_list(credits: Vec<String>) -> Vec<String> {
    let mut normalized: Vec<String> = credits
        .into_iter()
        .map(|credit| normalize_text(&credit))
        .filter(|credit| !credit.is_empty())
        .collect();
    normalized.sort();
    normalized.dedup();
    normalized
}

enum Descriptor {
    Standard,
    Token(String),
}

fn classify_descriptor(value: &str) -> Descriptor {
    let normalized = normalize_text(value);
    if normalized.is_empty() {
        return Descriptor::Standard;
    }
    if is_standard_descriptor(&normalized) {
        return Descriptor::Standard;
    }
    let key = normalized.strip_suffix(" version").unwrap_or(&normalized);
    if is_standard_descriptor(key) {
        return Descriptor::Standard;
    }

    if key == "live" {
        return Descriptor::Token("live".to_owned());
    }
    if let Some(qualifier) = key.strip_prefix("live ") {
        return Descriptor::Token(format!("live:{}", qualifier.trim_start_matches("at ")));
    }
    if key == "remix" {
        return Descriptor::Token("remix".to_owned());
    }
    if let Some(remixer) = key.strip_suffix(" remix") {
        return Descriptor::Token(format!("remix:{}", remixer.trim()));
    }
    if matches!(key, "acoustic" | "unplugged") {
        return Descriptor::Token("acoustic".to_owned());
    }
    if key == "instrumental" {
        return Descriptor::Token("instrumental".to_owned());
    }
    if key == "karaoke" {
        return Descriptor::Token("karaoke".to_owned());
    }
    if key == "demo" {
        return Descriptor::Token("demo".to_owned());
    }
    if key.contains("remaster") {
        return Descriptor::Token("remaster".to_owned());
    }
    if matches!(key, "radio edit" | "single edit" | "edit") {
        return Descriptor::Token(format!("edit:{}", key.replace(' ', "_")));
    }
    if matches!(key, "extended" | "extended mix" | "club mix") {
        return Descriptor::Token(match key {
            "club mix" => "club".to_owned(),
            _ => "extended".to_owned(),
        });
    }
    if matches!(key, "mono" | "stereo") {
        return Descriptor::Token(key.to_owned());
    }
    if matches!(key, "explicit" | "clean" | "dirty") {
        return Descriptor::Token(format!("lyric:{key}"));
    }

    Descriptor::Token(format!("unknown:{key}"))
}

fn is_standard_descriptor(key: &str) -> bool {
    matches!(
        key,
        "album version"
            | "original mix"
            | "original version"
            | "main version"
            | "original"
            | "lp version"
            | "deluxe"
            | "deluxe edition"
            | "special edition"
            | "anniversary edition"
            | "bonus track"
            | "from the film"
            | "from the motion picture"
    ) || key.starts_with("from the film ")
        || key.starts_with("from the motion picture ")
}

fn is_known_dash_descriptor(value: &str) -> bool {
    let (descriptor, featured) = split_featured(value);
    if !featured.is_empty() || descriptor.starts_with("with ") {
        return true;
    }
    descriptor.split(" - ").any(|part| {
        let key = normalize_text(part);
        !key.is_empty()
            && (is_standard_descriptor(&key)
                || matches!(
                    key.as_str(),
                    "live"
                        | "remix"
                        | "acoustic"
                        | "unplugged"
                        | "instrumental"
                        | "karaoke"
                        | "demo"
                        | "radio edit"
                        | "single edit"
                        | "edit"
                        | "extended"
                        | "extended mix"
                        | "club mix"
                        | "mono"
                        | "stereo"
                        | "explicit"
                        | "clean"
                        | "dirty"
                )
                || key.starts_with("live ")
                || key.ends_with(" remix")
                || key.contains("remaster"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_unaccented_and_full_width_text() {
        assert_eq!(normalize_text("Beyoncé"), "beyonce");
        assert_eq!(normalize_text("Ｔｏｋｙｏ"), "tokyo");
        assert_eq!(normalize_text("Straße"), "strasse");
        assert_eq!(normalize_text("Sigur Rós"), "sigur ros");
        assert_eq!(normalize_text("Rock & Roll"), "rock and roll");
        assert_eq!(normalize_text("Don’t Stop"), "dont stop");
        assert_eq!(normalize_text("A\u{200B}B"), "ab");
        assert_eq!(normalize_text("   "), "");
    }

    #[test]
    fn preserves_non_latin_letters() {
        assert_eq!(normalize_text("宇多田ヒカル"), "宇多田ヒカル");
        assert_eq!(normalize_text("Мельница"), "мельница");
    }

    #[test]
    fn parses_parenthesis_and_dash_editions() {
        let live = ParsedTitle::parse("Song (Live)");
        assert_eq!(live.base_key, "song");
        assert_eq!(live.edition.tokens, vec!["live".to_owned()]);

        let dash = ParsedTitle::parse("Song - Live");
        assert_eq!(dash.base_key, "song");
        assert_eq!(dash.edition.tokens, vec!["live".to_owned()]);

        let remaster = ParsedTitle::parse("Song (2011 Remastered)");
        assert_eq!(remaster.base_key, "song");
        assert_eq!(remaster.edition.tokens, vec!["remaster".to_owned()]);
    }

    #[test]
    fn parses_standard_and_album_decorations() {
        for title in [
            "Song (Album Version)",
            "Song (Original Mix)",
            "Song (Deluxe Edition)",
            "Song (Bonus Track)",
            "Song (From the Film Example)",
        ] {
            let parsed = ParsedTitle::parse(title);
            assert_eq!(parsed.base_key, "song", "{title}");
            assert!(parsed.edition.is_empty(), "{title}");
        }
    }

    #[test]
    fn parses_edition_descriptors_in_mixed_order_and_version_suffix() {
        let mixed = ParsedTitle::parse("Song (Live) - Remastered");
        assert_eq!(mixed.base_key, "song");
        assert_eq!(
            mixed.edition.tokens,
            vec!["live".to_owned(), "remaster".to_owned()]
        );

        let acoustic = ParsedTitle::parse("Song (Acoustic Version)");
        assert_eq!(acoustic.base_key, "song");
        assert_eq!(acoustic.edition.tokens, vec!["acoustic".to_owned()]);
    }

    #[test]
    fn splits_artist_and_connectors() {
        let parsed = ParsedArtist::parse("A and B");
        assert_eq!(parsed.credits, vec!["a".to_owned(), "b".to_owned()]);
    }

    #[test]
    fn unknown_parenthetical_is_identity_bearing() {
        let parsed = ParsedTitle::parse("Song (Nightcore)");
        assert_eq!(parsed.base_key, "song");
        assert_eq!(parsed.edition.tokens, vec!["unknown:nightcore".to_owned()]);
    }

    #[test]
    fn parses_featured_credits_from_title() {
        let parsed = ParsedTitle::parse("Song (feat. Example Guest)");
        assert_eq!(parsed.base_key, "song");
        assert_eq!(parsed.featured, vec!["example guest".to_owned()]);

        let plain = ParsedTitle::parse("With a Little Help from My Friends");
        assert_eq!(plain.base_key, "with a little help from my friends");
        assert_eq!(plain.featured, Vec::<String>::new());

        let trailing = ParsedTitle::parse("Song feat. Example Guest");
        assert_eq!(trailing.base_key, "song");
        assert_eq!(trailing.featured, vec!["example guest".to_owned()]);
    }

    #[test]
    fn parses_artist_credits_and_featured_roles() {
        let artist = ParsedArtist::parse("Example Artist feat. Example Guest");
        assert_eq!(artist.primary_key, "example artist");
        assert_eq!(
            artist.credits,
            vec!["example artist".to_owned(), "example guest".to_owned()]
        );
        assert_eq!(artist.featured, vec!["example guest".to_owned()]);

        let punctuation = ParsedArtist::parse("Earth, Wind & Fire");
        assert_eq!(punctuation.key, "earth wind and fire");
        assert_eq!(
            punctuation.credits,
            vec!["earth".to_owned(), "fire".to_owned(), "wind".to_owned()]
        );
    }
}
