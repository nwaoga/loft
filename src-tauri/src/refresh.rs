//! Which files of an older index are worth embedding again.
//!
//! Before the embedding server was given a 2,048-token batch it took at most
//! 512 tokens per input. A longer chunk had its vector made from its first
//! 600 bytes, or was dropped when even those were too long. The store kept
//! no record of either, so the files likely affected are picked here from
//! the chunks that were stored. The indexer then checks each chunk of a
//! picked file against the model's own tokenizer.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::chunk::{CHUNK_MAX, CHUNK_OVERLAP};
use crate::indexer::{EmbedTarget, MAX_CHUNKS_PER_FILE};
use crate::store::ChunkInput;

/// Bump when stored vectors should be made again for some files (see
/// `Store::upgrade_embeddings`). 1: 512 tokens per input. 2: 2,048.
pub const EMBED_INDEX_VERSION: u32 = 2;

/// The most tokens the embedding server took in one input under version 1.
pub const OLD_MAX_TOKENS: usize = 512;

/// A chunk estimated above this many tokens marks its file. A little under
/// the old limit, because the estimate is rough and a file picked for
/// nothing costs only a re-read and a token count.
const SUSPECT_TOKENS: f32 = 480.0;

/// Tokens for the model's prefix and the file name sent with every chunk.
const OVERHEAD_TOKENS: f32 = 12.0;

/// What a piece of text is made of, as far as tokenizers care.
#[derive(Default)]
struct Shape {
    words: f32,
    letters: f32,
    inner_capitals: f32,
    digits: f32,
    digit_runs: f32,
    punctuation: f32,
    accented: f32,
    other_scripts: f32,
    indic: f32,
    cjk: f32,
    symbols: f32,
    long_words: f32,
    newlines: f32,
}

/// Fitted by hand to token counts of prose, code, data and a dozen languages.
const NOMIC: Shape = Shape {
    words: 0.9, letters: 0.03, inner_capitals: 0.4, digits: 0.5, digit_runs: 0.5, punctuation: 1.0,
    accented: 3.0, other_scripts: 1.0, indic: 0.6, cjk: 1.05, symbols: 0.5, long_words: 0.6, newlines: 0.2,
};
const GEMMA: Shape = Shape {
    words: 0.8, letters: 0.06, inner_capitals: 0.2, digits: 1.0, digit_runs: 0.5, punctuation: 0.65,
    accented: 1.2, other_scripts: 0.4, indic: 0.35, cjk: 0.65, symbols: 0.8, long_words: 0.5, newlines: 1.2,
};

fn shape(text: &str) -> Shape {
    #[derive(PartialEq, Clone, Copy)]
    enum Class { Letter, Digit, Other }
    let mut s = Shape::default();
    let mut prev = Class::Other;
    let mut run = 0usize;
    for c in text.chars() {
        let o = c as u32;
        let mut class = Class::Other;
        let latin = c.is_ascii_alphabetic() || (((0xc0..0x250).contains(&o) || (0x1e00..0x1f00).contains(&o)) && c.is_alphabetic());
        if latin {
            class = Class::Letter;
            s.letters += 1.0;
            run += 1;
            if prev != Class::Letter {
                s.words += 1.0;
            } else if c.is_ascii_uppercase() {
                s.inner_capitals += 1.0;
            }
            if !c.is_ascii() {
                s.accented += 1.0;
            }
        } else if c.is_ascii_digit() {
            class = Class::Digit;
            s.digits += 1.0;
            if prev != Class::Digit {
                s.digit_runs += 1.0;
            }
        } else if c == '\n' {
            s.newlines += 1.0;
        } else if c.is_whitespace() {
        } else if c.is_ascii() {
            s.punctuation += 1.0;
        } else if c.is_alphabetic() {
            if o >= 0x2e80 {
                s.cjk += 1.0;
            } else if (0x900..0x1100).contains(&o) {
                s.indic += 1.0;
            } else {
                s.other_scripts += 1.0;
            }
        } else {
            s.symbols += 1.0;
        }
        if class != Class::Letter {
            s.long_words += run.saturating_sub(8) as f32;
            run = 0;
        }
        prev = class;
    }
    s.long_words += run.saturating_sub(8) as f32;
    s
}

fn weigh(s: &Shape, w: &Shape) -> f32 {
    OVERHEAD_TOKENS
        + s.words * w.words
        + s.letters * w.letters
        + s.inner_capitals * w.inner_capitals
        + s.digits * w.digits
        + s.digit_runs * w.digit_runs
        + s.punctuation * w.punctuation
        + s.accented * w.accented
        + s.other_scripts * w.other_scripts
        + s.indic * w.indic
        + s.cjk * w.cjk
        + s.symbols * w.symbols
        + s.long_words * w.long_words
        + s.newlines * w.newlines
}

/// Roughly how many tokens `text` takes with the embedding model `model`.
/// For a model that was not measured, the higher of the two estimates.
fn estimate_tokens(text: &str, model: &str) -> f32 {
    let s = shape(text);
    if model.starts_with("nomic") {
        weigh(&s, &NOMIC)
    } else if model.starts_with("embeddinggemma") {
        weigh(&s, &GEMMA)
    } else {
        weigh(&s, &NOMIC).max(weigh(&s, &GEMMA))
    }
}

/// True when a chunk of this many bytes could have been over the old limit.
/// Text takes at most about one token per byte.
fn could_exceed(bytes: usize, overhead: usize) -> bool {
    bytes + overhead > OLD_MAX_TOKENS
}

/// True when this stored chunk may have been too long for the old limit.
pub fn suspect_chunk(text: &str, model: &str) -> bool {
    could_exceed(text.len(), 64) && estimate_tokens(text, model) > SUSPECT_TOKENS
}

/// True when a plain-text file's stored chunks hold so much less than the
/// file that chunks may have been dropped. Dropped chunks left no trace, and
/// this only catches a large loss: padding and blank lines also shrink a
/// file, so a stricter rule would pick many sound files. Files cut short by
/// the chunk cap are expected to be short.
pub fn may_have_lost_chunks(kind: &str, size: i64, chunks: usize, stored_bytes: usize) -> bool {
    kind == "text"
        && chunks > 0
        && chunks < MAX_CHUNKS_PER_FILE
        && size > OLD_MAX_TOKENS as i64
        && (stored_bytes as i64) * 2 < size
}

/// True when two neighbouring stored chunks of the same text lack the overlap
/// the chunker gives neighbours, which suggests a chunk between them was
/// dropped. Mostly nothing is assumed where the chunker may have left the
/// overlap out itself; a file picked for nothing is only read again.
pub fn gap_between(prev: &str, next: &str) -> bool {
    if prev.len() <= CHUNK_OVERLAP {
        return false;
    }
    // The chunker carries over what follows the first space in the last
    // `CHUNK_OVERLAP` bytes. It counts trailing line breaks that were trimmed
    // off `prev`, so the true overlap may start a word later than this.
    let mut from = prev.len() - CHUNK_OVERLAP;
    while !prev.is_char_boundary(from) {
        from += 1;
    }
    let tail = &prev[from..];
    let expected = tail.find(char::is_whitespace).map_or("", |i| tail[i..].trim_start());
    let later = expected.find(char::is_whitespace).map_or("", |i| expected[i..].trim_start());
    const LEAST: usize = 24; // shorter matches happen by chance
    if later.len() < LEAST {
        return false;
    }
    // Before a piece too long to follow the overlap, the chunker leaves the
    // overlap out. Pieces end at these separators, the coarsest that applies.
    let room = (CHUNK_MAX - expected.len()).saturating_sub(8);
    // A chunk with no blank line in text that has them is likely one such
    // paragraph; in text without them (logs, tables) pieces are lines.
    let paragraphs = prev.contains("\n\n") || next.contains("\n\n");
    let separators: &[&str] = if paragraphs { &["\n\n"] } else { &["\n", ". ", " "] };
    let piece = separators.iter().find_map(|sep| next.find(sep).map(|i| i + sep.len()));
    if next.len() > room && piece.unwrap_or(next.len()) > room {
        return false;
    }
    let (a, b) = (expected.as_bytes(), next.as_bytes());
    !(LEAST..=a.len()).any(|n| b.starts_with(&a[a.len() - n..]))
}

/// For each of `chunks`, the stored vector to keep, or `None` where one has
/// to be made: the chunk is new (it was dropped before) or was too long for
/// the old limit. `None` overall means the run was cancelled.
///
/// The server's tokenizer gives the count. If it cannot, every chunk long
/// enough to have been over the limit is embedded again.
pub async fn reusable_vectors(
    embed: &EmbedTarget,
    file_name: &str,
    chunks: &[ChunkInput],
    stored: &[(ChunkInput, Vec<f32>)],
    cancel: &AtomicBool,
) -> Option<Vec<Option<Vec<f32>>>> {
    let stored: HashMap<&str, &Vec<f32>> = stored.iter().map(|(c, v)| (c.text.as_str(), v)).collect();
    let client = reqwest::Client::new();
    let mut can_count = true;
    let overhead = embed.doc_prefix.len() + file_name.len() + 4;
    let mut keep = Vec::with_capacity(chunks.len());
    for chunk in chunks {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let Some(vector) = stored.get(chunk.text.as_str()) else {
            keep.push(None);
            continue;
        };
        let fits = if !could_exceed(chunk.text.len(), overhead) {
            true
        } else if can_count {
            let input = crate::indexer::embed_input(embed, file_name, &chunk.text);
            match crate::embed::count_tokens(&client, embed.port, &input).await {
                Some(n) => n <= OLD_MAX_TOKENS,
                None => {
                    can_count = false;
                    false
                }
            }
        } else {
            false
        };
        keep.push(fits.then(|| (*vector).clone()));
    }
    Some(keep)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn prose() -> String {
        "The committee met on Tuesday to discuss the repairs to the old bridge. Several residents argued that the work should wait until spring, when the river is lower and the contractors are less busy. "
            .repeat(8)
    }

    pub fn table() -> String {
        (0..30).map(|i| format!("2026-03-{:02},INV-{:05},{}.{:02},{},paid\n", i % 28 + 1, i * 731, i * 37, i * 3, i % 9)).collect()
    }

    #[test]
    fn dense_chunks_are_suspect_and_prose_is_not() {
        let code = "    for (let i = 0; i < xs.length; i++) { total += xs[i].value ?? 0; if (total > max) { break; } }\n".repeat(16);
        for model in ["nomic-embed-text-v1.5", "embeddinggemma-300m", "bge-m3"] {
            assert!(!suspect_chunk(&prose(), model), "{model}");
            assert!(suspect_chunk(&table(), model), "{model}");
            assert!(suspect_chunk(&code, model), "{model}");
            assert!(!suspect_chunk(&table()[..300], model), "too short to exceed the limit");
        }
        // Nomic spends far more tokens on Cyrillic than EmbeddingGemma does.
        let russian = "Комитет собрался во вторник, чтобы обсудить ремонт старого моста. ".repeat(13);
        assert!(suspect_chunk(&russian, "nomic-embed-text-v1.5"));
        assert!(!suspect_chunk(&russian, "embeddinggemma-300m"));
    }

    #[test]
    fn only_a_large_loss_in_a_text_file_suggests_dropped_chunks() {
        assert!(may_have_lost_chunks("text", 10_000, 2, 3_000));
        assert!(!may_have_lost_chunks("text", 10_000, 7, 9_500));
        assert!(!may_have_lost_chunks("pdf", 10_000, 2, 3_000));
        assert!(!may_have_lost_chunks("text", 10_000, 0, 0));
        assert!(!may_have_lost_chunks("text", 400, 1, 100));
        assert!(!may_have_lost_chunks("text", 5_000_000, MAX_CHUNKS_PER_FILE, 2_000_000));
    }

    #[test]
    fn a_missing_overlap_suggests_a_dropped_chunk() {
        use crate::chunk::split_text;
        let text: String = (0..400).map(|i| format!("Entry {i} of the harbour log, written by hand.\n")).collect();
        let chunks = split_text(&text, CHUNK_MAX, CHUNK_OVERLAP);
        assert!(chunks.len() > 5);
        assert!(chunks.windows(2).all(|w| !gap_between(&w[0], &w[1])));
        assert!(gap_between(&chunks[0], &chunks[2]));
        // No overlap is expected after a short chunk or one without spaces.
        assert!(!gap_between("short", &chunks[2]));
        assert!(!gap_between(&"語".repeat(500), &chunks[2]));
    }
}
