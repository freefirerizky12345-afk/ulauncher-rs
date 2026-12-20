//! Splitting a result name into highlighted and plain runs, mirroring
//! `ulauncher/ui/helpers/text_highlighter.py`.

use crate::fuzzy::get_matching_blocks;

/// `(text, is_highlight)` runs covering `text` in order.
pub fn highlight_text(query_str: &str, text: &str) -> Vec<(String, bool)> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut block_index = 0usize;
    for block in get_matching_blocks(query_str, text).blocks {
        let chars_len = block.text.chars().count();
        if block.index != block_index {
            out.push((chars[block_index..block.index].iter().collect(), false));
        }
        out.push((block.text, true));
        block_index = block.index + chars_len;
    }
    if block_index < chars.len() {
        out.push((chars[block_index..].iter().collect(), false));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::highlight_text as hl;

    fn pairs(items: Vec<(String, bool)>) -> Vec<(String, bool)> {
        items
    }

    #[test]
    fn splits_like_the_python_helper() {
        assert_eq!(
            pairs(hl("fifox", "Firefox")),
            vec![
                ("Fi".to_string(), true),
                ("re".to_string(), false),
                ("fox".to_string(), true)
            ]
        );
        assert_eq!(
            pairs(hl("hell wo", "hello world")),
            vec![
                ("hell".to_string(), true),
                ("o".to_string(), false),
                (" wo".to_string(), true),
                ("rld".to_string(), false)
            ]
        );
        assert_eq!(
            pairs(hl("dome", "Documents")),
            vec![
                ("Do".to_string(), true),
                ("cu".to_string(), false),
                ("me".to_string(), true),
                ("nts".to_string(), false)
            ]
        );
        assert_eq!(
            pairs(hl("e tom", "São tomé & príncipe")),
            vec![
                ("São".to_string(), false),
                (" tom".to_string(), true),
                ("é & príncipe".to_string(), false)
            ]
        );
        assert_eq!(
            pairs(hl("date", "Date &amp; Time")),
            vec![
                ("Date".to_string(), true),
                (" &amp; Time".to_string(), false)
            ]
        );
        assert_eq!(
            pairs(hl("or", "Örebro")),
            vec![("Ör".to_string(), true), ("ebro".to_string(), false)]
        );
        assert_eq!(
            pairs(hl("ör", "Örebro")),
            vec![("Ör".to_string(), true), ("ebro".to_string(), false)]
        );
    }

    #[test]
    fn empty_query_is_one_plain_run() {
        assert_eq!(hl("", "Firefox"), vec![("Firefox".to_string(), false)]);
    }
}
