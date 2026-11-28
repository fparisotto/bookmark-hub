use std::ops::Range;
use std::sync::OnceLock;

use tokenizers::tokenizer::Tokenizer;

const TOKENIZER_MODEL: &str = "bert-base-cased";

fn tokenizer() -> anyhow::Result<&'static Tokenizer> {
    static TOKENIZER: OnceLock<Tokenizer> = OnceLock::new();
    if let Some(tokenizer) = TOKENIZER.get() {
        return Ok(tokenizer);
    }
    let loaded =
        Tokenizer::from_pretrained(TOKENIZER_MODEL, None).map_err(anyhow::Error::from_boxed)?;
    Ok(TOKENIZER.get_or_init(|| loaded))
}

/// Count tokens in text using BERT tokenizer
pub fn count_tokens(text: &str) -> anyhow::Result<usize> {
    let encoding = tokenizer()?
        .encode(text, false)
        .map_err(anyhow::Error::from_boxed)?;
    Ok(encoding.get_ids().len())
}

/// Token index ranges of `size` tokens that advance by `size - overlap`. The
/// last range is shorter when the tokens do not fill it, so every token is in
/// at least one range.
fn window_ranges(token_count: usize, size: usize, overlap: usize) -> Vec<Range<usize>> {
    let step = size - overlap;
    let mut ranges = Vec::new();
    let mut start = 0;
    while start < token_count {
        let end = (start + size).min(token_count);
        ranges.push(start..end);
        if end == token_count {
            break;
        }
        start += step;
    }
    ranges
}

/// Split `text` into overlapping chunks of at most `size` tokens. Each chunk
/// is a slice of the original text, cut at token boundaries.
pub fn windowed_chunks(
    size: usize,
    edge_overlap: usize,
    text: &str,
) -> anyhow::Result<Vec<String>> {
    let encoding = tokenizer()?
        .encode(text, false)
        .map_err(anyhow::Error::from_boxed)?;
    let offsets = encoding.get_offsets();
    window_ranges(offsets.len(), size, edge_overlap)
        .into_iter()
        .map(|range| {
            let start = offsets[range.start].0;
            let end = offsets[range.end - 1].1;
            text.get(start..end)
                .map(str::to_owned)
                .ok_or_else(|| anyhow::anyhow!("Token offsets {start}..{end} are not valid"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::window_ranges;

    #[test]
    fn short_input_is_one_range() {
        assert_eq!(window_ranges(5, 10, 2), vec![0..5]);
        assert_eq!(window_ranges(10, 10, 2), vec![0..10]);
        assert!(window_ranges(0, 10, 2).is_empty());
    }

    #[test]
    fn last_range_keeps_the_tail() {
        assert_eq!(window_ranges(25, 10, 2), vec![0..10, 8..18, 16..25]);
    }

    #[test]
    fn exact_fit_has_no_extra_range() {
        assert_eq!(window_ranges(18, 10, 2), vec![0..10, 8..18]);
    }
}
