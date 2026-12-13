//! Small in-repository fuzzy similarity helpers.
//!
//! Fuzzy similarity is used only to rank search rows. It never promotes a row
//! to an automatic match. The implementation is deliberately dependency-free
//! and bounded by the normalized key length.

use std::collections::BTreeSet;

/// Returns a deterministic title similarity in `0.0..=1.0`.
#[must_use]
pub fn title_similarity(left: &str, right: &str) -> f32 {
    if left.is_empty() || right.is_empty() {
        return 0.0;
    }
    if left == right {
        return 1.0;
    }

    let direct = jaro_winkler(left, right);
    let sorted = jaro_winkler(&sorted_words(left), &sorted_words(right));
    let token_set = token_set_dice(left, right);
    direct.max(sorted).max(token_set).clamp(0.0, 1.0)
}

fn sorted_words(value: &str) -> String {
    let mut words: Vec<&str> = value.split_whitespace().collect();
    words.sort_unstable();
    words.join(" ")
}

fn token_set_dice(left: &str, right: &str) -> f32 {
    let left: BTreeSet<&str> = left.split_whitespace().collect();
    let right: BTreeSet<&str> = right.split_whitespace().collect();
    if left.is_empty() || right.is_empty() {
        return 0.0;
    }
    let intersection = left.intersection(&right).count();
    #[allow(clippy::cast_precision_loss)]
    {
        (2.0 * intersection as f32) / ((left.len() + right.len()) as f32)
    }
}

#[allow(clippy::cast_precision_loss)]
fn jaro_winkler(left: &str, right: &str) -> f32 {
    let left: Vec<char> = left.chars().collect();
    let right: Vec<char> = right.chars().collect();
    if left.is_empty() || right.is_empty() {
        return 0.0;
    }

    let match_distance = left.len().max(right.len()) / 2;
    let mut left_matches = vec![false; left.len()];
    let mut right_matches = vec![false; right.len()];
    let mut matches = 0_usize;

    for (left_index, left_character) in left.iter().enumerate() {
        let start = left_index.saturating_sub(match_distance);
        let end = (left_index + match_distance + 1).min(right.len());
        for right_index in start..end {
            if !right_matches[right_index] && *left_character == right[right_index] {
                left_matches[left_index] = true;
                right_matches[right_index] = true;
                matches += 1;
                break;
            }
        }
    }

    if matches == 0 {
        return 0.0;
    }

    let mut transpositions = 0_usize;
    let mut right_index = 0_usize;
    for (left_index, matched) in left_matches.iter().enumerate() {
        if !matched {
            continue;
        }
        while right_index < right.len() && !right_matches[right_index] {
            right_index += 1;
        }
        if right_index < right.len() && left[left_index] != right[right_index] {
            transpositions += 1;
        }
        right_index += 1;
    }

    let matches_f32 = matches as f32;
    let jaro = ((matches_f32 / left.len() as f32)
        + (matches_f32 / right.len() as f32)
        + ((matches_f32 - (transpositions as f32 / 2.0)) / matches_f32))
        / 3.0;

    let prefix = left
        .iter()
        .zip(right.iter())
        .take(4)
        .take_while(|(left, right)| left == right)
        .count() as f32;
    (jaro + (prefix * 0.1 * (1.0 - jaro))).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_and_empty_values() {
        assert_eq!(title_similarity("song", "song"), 1.0);
        assert_eq!(title_similarity("", "song"), 0.0);
        assert_eq!(title_similarity("song", ""), 0.0);
    }

    #[test]
    fn handles_typos_and_word_order() {
        assert!(title_similarity("midnight signal", "midnite signal") > 0.8);
        assert!(title_similarity("midnight signal", "signal midnight") > 0.9);
        assert!(title_similarity("midnight signal", "unrelated title") < 0.5);
    }
}
