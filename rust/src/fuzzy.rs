use icu_casemap::CaseMapper;
use icu_properties::{
    props::{GeneralCategory, GeneralCategoryGroup},
    CodePointMapData,
};
use unicode_normalization::UnicodeNormalization;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchingBlock {
    pub index: usize,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchingBlocks {
    pub blocks: Vec<MatchingBlock>,
    pub matching_chars: usize,
}

#[derive(Debug, Clone)]
struct NormalizedText {
    chars: Vec<char>,
    original_indexes: Vec<usize>,
}

impl NormalizedText {
    fn new(text: &str) -> Self {
        let case_mapper = CaseMapper::new();
        let categories = CodePointMapData::<GeneralCategory>::new();
        let mut chars = Vec::new();
        let mut original_indexes = Vec::new();

        for (original_index, original_char) in text.chars().enumerate() {
            let original_char_string = original_char.to_string();
            let folded = case_mapper.fold_string(&original_char_string);
            for normalized_char in folded.nfd() {
                let category = categories.get(normalized_char);
                let is_nonspacing_mark = category == GeneralCategory::NonspacingMark;
                let is_non_ascii_punctuation = !normalized_char.is_ascii()
                    && GeneralCategoryGroup::Punctuation.contains(category);
                if is_nonspacing_mark || is_non_ascii_punctuation {
                    continue;
                }

                chars.push(normalized_char);
                original_indexes.push(original_index);
            }
        }

        Self {
            chars,
            original_indexes,
        }
    }

    fn original_span(&self, start: usize, length: usize) -> (usize, usize) {
        (
            self.original_indexes[start],
            self.original_indexes[start + length - 1] + 1,
        )
    }
}

pub fn normalize(text: &str) -> String {
    NormalizedText::new(text).chars.into_iter().collect()
}

pub fn get_matching_blocks(query: &str, text: &str) -> MatchingBlocks {
    let query_chars: Vec<char> = normalize(query).chars().collect();
    let normalized_text = NormalizedText::new(text);
    let mut matching_blocks = find_matching_blocks(&query_chars, &normalized_text.chars);
    matching_blocks
        .sort_unstable_by_key(|(query_index, text_index, _)| (*query_index, *text_index));

    let original_chars: Vec<char> = text.chars().collect();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut matching_chars = 0;

    for (_, text_index, length) in matching_blocks {
        let (start, end) = normalized_text.original_span(text_index, length);
        matching_chars += length;
        if let Some(previous) = spans.last_mut() {
            if start < previous.1 {
                previous.1 = end;
                continue;
            }
        }
        spans.push((start, end));
    }

    let blocks = spans
        .into_iter()
        .map(|(start, end)| MatchingBlock {
            index: start,
            text: original_chars[start..end].iter().collect(),
        })
        .collect();

    MatchingBlocks {
        blocks,
        matching_chars,
    }
}

pub fn get_score(query: &str, text: &str) -> f64 {
    if query.is_empty() || text.is_empty() {
        return 0.0;
    }

    let query_chars: Vec<char> = query.chars().collect();
    let text_chars: Vec<char> = text.chars().collect();
    let query_len = query_chars.len();
    let max_len = query_len.max(text_chars.len());
    let matches = get_matching_blocks(query, text);

    let mut base_similarity = matches.matching_chars as f64 / query_len as f64;
    for block in &matches.blocks {
        let is_word_boundary = block.index == 0 || text_chars[block.index - 1] == ' ';
        if !is_word_boundary {
            base_similarity -= 0.5 / query_len as f64;
        }
    }

    let score = 100.0 * base_similarity * query_len as f64
        / (query_len as f64 + (max_len - query_len) as f64 * 0.001);
    score.min(100.0)
}

fn find_matching_blocks(a: &[char], b: &[char]) -> Vec<(usize, usize, usize)> {
    let mut b_positions: std::collections::HashMap<char, Vec<usize>> =
        std::collections::HashMap::new();
    for (index, ch) in b.iter().copied().enumerate() {
        b_positions.entry(ch).or_default().push(index);
    }

    // Python's SequenceMatcher enables autojunk by default and ignores elements that
    // occur in more than 1% of a text of at least 200 characters.
    if b.len() >= 200 {
        let threshold = b.len() / 100 + 1;
        b_positions.retain(|_, positions| positions.len() <= threshold);
    }

    let mut pending = vec![(0, a.len(), 0, b.len())];
    let mut matches = Vec::new();
    while let Some((a_start, a_end, b_start, b_end)) = pending.pop() {
        let (best_a, best_b, best_size) =
            find_longest_match(a, b, &b_positions, a_start, a_end, b_start, b_end);
        if best_size == 0 {
            continue;
        }

        matches.push((best_a, best_b, best_size));
        if a_start < best_a && b_start < best_b {
            pending.push((a_start, best_a, b_start, best_b));
        }
        if best_a + best_size < a_end && best_b + best_size < b_end {
            pending.push((best_a + best_size, a_end, best_b + best_size, b_end));
        }
    }

    matches.sort_unstable();
    matches
}

fn find_longest_match(
    a: &[char],
    b: &[char],
    b_positions: &std::collections::HashMap<char, Vec<usize>>,
    a_start: usize,
    a_end: usize,
    b_start: usize,
    b_end: usize,
) -> (usize, usize, usize) {
    let (mut best_a, mut best_b, mut best_size) = (a_start, b_start, 0);
    let mut previous_lengths = std::collections::HashMap::<usize, usize>::new();

    for (a_index, a_char) in a.iter().copied().enumerate().take(a_end).skip(a_start) {
        let mut current_lengths = std::collections::HashMap::new();
        if let Some(positions) = b_positions.get(&a_char) {
            for &b_index in positions.iter().take_while(|&&index| index < b_end) {
                if b_index < b_start {
                    continue;
                }
                let previous_length = b_index
                    .checked_sub(1)
                    .and_then(|previous_index| previous_lengths.get(&previous_index))
                    .copied()
                    .unwrap_or(0);
                let length = previous_length + 1;
                current_lengths.insert(b_index, length);
                if length > best_size {
                    best_a = a_index + 1 - length;
                    best_b = b_index + 1 - length;
                    best_size = length;
                }
            }
        }
        previous_lengths = current_lengths;
    }

    while best_a > a_start && best_b > b_start && a[best_a - 1] == b[best_b - 1] {
        best_a -= 1;
        best_b -= 1;
        best_size += 1;
    }
    while best_a + best_size < a_end
        && best_b + best_size < b_end
        && a[best_a + best_size] == b[best_b + best_size]
    {
        best_size += 1;
    }

    (best_a, best_b, best_size)
}

#[cfg(test)]
mod tests {
    use super::{get_matching_blocks, get_score, normalize};

    #[test]
    fn normalization_matches_python_behavior() {
        assert_eq!(normalize("Virransäästö"), "virransaasto");
        assert_eq!(normalize("Éditeur d’image GIMP"), "editeur dimage gimp");
        assert_eq!(
            normalize("Ögbelgilengen Uyğulamalar"),
            "ogbelgilengen uygulamalar"
        );
        assert_eq!(normalize("Füße"), "fusse");
        assert_eq!(normalize("Вычислитель"), "вычислитель");
        assert_eq!(normalize("مُحَرِّر"), "محرر");
    }

    #[test]
    fn matching_blocks_preserve_original_character_positions() {
        let matches = get_matching_blocks("thfima", "Thunar File Manager");
        assert_eq!(
            matches
                .blocks
                .iter()
                .map(|block| (block.index, block.text.as_str()))
                .collect::<Vec<_>>(),
            vec![(0, "Th"), (7, "Fi"), (12, "Ma")]
        );
        assert_eq!(matches.matching_chars, 6);

        let matches = get_matching_blocks("fuss", "Fußball");
        assert_eq!(matches.blocks[0].index, 0);
        assert_eq!(matches.blocks[0].text, "Fuß");
        assert_eq!(matches.matching_chars, 4);

        let matches = get_matching_blocks("gimp", "Éditeur d’image GIMP");
        assert_eq!(matches.blocks[0].index, 16);
        assert_eq!(matches.blocks[0].text, "GIMP");

        let matches = get_matching_blocks("sxs", "ß");
        assert_eq!(matches.blocks[0].text, "ß");
        assert_eq!(matches.matching_chars, 2);
    }

    #[test]
    fn scoring_prefers_word_matches_and_handles_empty_queries() {
        assert!(get_score("calc", "Contacts") < get_score("calc", "LibreOffice Calc"));
        assert!(get_score("pla", "Pycharm") < get_score("pla", "Google Play Music"));
        assert_eq!(get_score("", "LibreOffice Calc"), 0.0);
        assert_eq!(get_score("0", "LibreOffice Calc"), 0.0);
        assert!(get_score("straße", "Straße") <= 100.0);
    }
}
