//! Optional model-based compression of comment text (issue #396).
//!
//! An experiment, off by default at every layer: the `compress` cargo
//! feature is not a default feature, no model is configured unless the
//! operator names local model, tokenizer and ONNX Runtime files, and a
//! call compresses only when it asks (`compress: true` on
//! `bug_comments`). Nothing here downloads anything, at build time or at
//! startup: `ort` is built with `load-dynamic` against the operator's
//! `libonnxruntime`, and the model is the operator's local file.
//!
//! The model (Kompress, a ModernBERT token classifier) scores each word
//! keep or drop. It has no decoder, so the output is built by selecting
//! a subsequence of the input words, in order, joined with single
//! spaces — it can drop words, never invent, reorder or rewrite one.
//! That guarantee is by construction in `compress_with`: the only
//! text it can emit is input words at increasing indices. A
//! must-keep layer (`is_must_keep`) additionally pins bug ids, URLs,
//! numbers, versions, paths and negations whatever the model scores,
//! because the model alone drops numbers and negations.
//!
//! Compression runs last, per comment, on text that already passed the
//! private-comment filter (I5) and the duplicate-marker scrub (I14);
//! it only ever sees what the client was already going to be shown, so
//! it cannot surface anything the guard withheld. JSON structure is
//! never touched: only a comment's `text` string is replaced, with a
//! sibling `text_compressed` size marker, never an in-text marker.

use std::path::Path;

/// Words per inference chunk. Coupled to the model's training window;
/// kompress-v2-base was trained for 350-word chunks.
#[cfg(any(feature = "compress", test))]
const CHUNK_WORDS: usize = 350;
/// Longest token sequence one chunk may produce. A chunk whose words
/// tokenize past this is split and rescored, so every scored word is
/// seen whole; a single word past it is kept unscored.
#[cfg(feature = "compress")]
const MAX_SEQ_LEN: usize = 512;
/// Keep a word when its score exceeds this, matching the model's own
/// keep threshold.
#[cfg(any(feature = "compress", test))]
const SCORE_THRESHOLD: f32 = 0.5;

/// One comment's text after compression, with the sizes the sibling
/// `text_compressed` marker reports. Produced only when at least one
/// word was dropped; a comment nothing was dropped from keeps its
/// original text byte for byte and carries no marker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompressedText {
    /// The kept words, in input order, joined with single spaces.
    pub text: String,
    /// Characters in the text before compression.
    pub original_chars: usize,
    /// Characters in `text`.
    pub kept_chars: usize,
}

/// A comment-text compressor. The production implementation is the
/// Kompress ONNX model behind the `compress` feature; tests substitute
/// a fake scorer so the subsequence and must-keep guarantees run
/// without a model file.
///
/// Implementations must be callable from a blocking thread: inference
/// is synchronous CPU work, and the server runs it through
/// `spawn_blocking`, never on a Tokio worker.
pub trait CommentCompressor: Send + Sync {
    /// Compress one comment's text. `Ok(None)` means nothing was
    /// dropped and the caller serves the original unchanged.
    ///
    /// # Errors
    /// Any inference failure. The caller serves the original text —
    /// it already passed every guard — and logs the failure without
    /// the comment text.
    fn compress(&self, text: &str) -> anyhow::Result<Option<CompressedText>>;
}

/// Words that must survive whatever the model scores, matched as whole
/// words after trimming surrounding punctuation, case-insensitively.
/// Dropping a negation inverts the sentence; it does not shorten it.
#[cfg(any(feature = "compress", test))]
const NEGATIONS: &[&str] = &[
    "not",
    "never",
    "no",
    "none",
    "cannot",
    "can't",
    "don't",
    "doesn't",
    "didn't",
    "won't",
    "wouldn't",
    "shouldn't",
    "couldn't",
    "mustn't",
    "isn't",
    "aren't",
    "wasn't",
    "weren't",
    "haven't",
    "hasn't",
    "hadn't",
    "ain't",
    "shan't",
    "needn't",
    "daren't",
    "without",
    "nor",
    "neither",
    "nothing",
    "nobody",
    "nowhere",
    "no-one",
];

/// Whether `word` always survives compression: anything carrying a
/// digit (bug ids, numbers, versions, dates, hex), a URL, a path
/// (slash or backslash), a dotted name (file names, qualified names),
/// an address or mention (`@`), or a negation. Deliberately
/// conservative — keeping a word costs a few tokens, dropping one of
/// these costs the fact it carried.
#[cfg(any(feature = "compress", test))]
pub(crate) fn is_must_keep(word: &str) -> bool {
    if word.chars().any(|c| c.is_ascii_digit()) {
        return true;
    }
    if word.contains("://") || word.contains('/') || word.contains('\\') || word.contains('@') {
        return true;
    }
    // A dot with alphanumerics on both sides: `main.rs`,
    // `std::io.Error`, `example.com`. A sentence-final period has
    // nothing after it and does not pin the word.
    let bytes = word.as_bytes();
    if bytes.iter().enumerate().any(|(i, &b)| {
        b == b'.'
            && i > 0
            && bytes[i - 1].is_ascii_alphanumeric()
            && bytes.get(i + 1).is_some_and(u8::is_ascii_alphanumeric)
    }) {
        return true;
    }
    // Pasted Bugzilla text carries typographic apostrophes
    // (don’t, can’t) at least as often as ASCII ones; fold every
    // apostrophe shape to ASCII before matching, or the negation
    // pin silently misses exactly the text it exists for. Quotes
    // around the word (‘never’) trim with the other punctuation.
    let core: String = word
        .trim_matches(|c: char| !c.is_alphanumeric() && !is_apostrophe(c))
        .chars()
        .map(|c| if is_apostrophe(c) { '\'' } else { c })
        .collect::<String>()
        .to_ascii_lowercase();
    NEGATIONS.contains(&core.trim_matches('\''))
}

/// Apostrophe shapes pasted text arrives with: ASCII, the
/// typographic pair, the modifier letter and the prime.
#[cfg(any(feature = "compress", test))]
fn is_apostrophe(c: char) -> bool {
    matches!(c, '\'' | '\u{2019}' | '\u{2018}' | '\u{2bc}' | '\u{2032}')
}

/// The indices of the words to keep, in increasing order: a word
/// survives when its score exceeds the threshold or it is must-keep.
/// A score vector that does not line up with the words, or carries
/// a non-finite score, keeps everything — a misaligned or broken
/// score must never drop a word it did not judge.
#[cfg(any(feature = "compress", test))]
pub(crate) fn kept_indices(words: &[&str], scores: &[f32]) -> Vec<usize> {
    if scores.len() != words.len() || scores.iter().any(|score| !score.is_finite()) {
        return (0..words.len()).collect();
    }
    words
        .iter()
        .enumerate()
        .filter(|(i, word)| scores[*i] > SCORE_THRESHOLD || is_must_keep(word))
        .map(|(i, _)| i)
        .collect()
}

/// Score one chunk of words, one score per word.
#[cfg(any(feature = "compress", test))]
pub(crate) trait WordScorer {
    fn score_words(&self, words: &[&str]) -> anyhow::Result<Vec<f32>>;
}

/// Compress `text` with `scorer`, chunk by chunk. The emitted text is
/// a subsequence of the input words by construction: it is built only
/// from `kept_indices` over each chunk, in order.
#[cfg(any(feature = "compress", test))]
pub(crate) fn compress_with(
    scorer: &impl WordScorer,
    text: &str,
) -> anyhow::Result<Option<CompressedText>> {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.len() < 2 {
        return Ok(None);
    }
    let mut kept: Vec<&str> = Vec::with_capacity(words.len());
    for chunk in words.chunks(CHUNK_WORDS) {
        let scores = scorer.score_words(chunk)?;
        for index in kept_indices(chunk, &scores) {
            kept.push(chunk[index]);
        }
    }
    if kept.len() == words.len() {
        return Ok(None);
    }
    let compressed = kept.join(" ");
    Ok(Some(CompressedText {
        kept_chars: compressed.chars().count(),
        original_chars: text.chars().count(),
        text: compressed,
    }))
}

/// Reduce per-token `final_scores` to one score per word, the max
/// over the word's tokens. Fail closed on every misalignment: a
/// shape or length that is not one score per token, a non-finite
/// score, a token naming a word outside the chunk, or a word no
/// token scored. Any of those means the operator's model and
/// tokenizer do not pair up, and the caller serves the vetted
/// original instead of a comment cut by scores that never judged
/// its words.
#[cfg(any(feature = "compress", test))]
fn reduce_token_scores(
    word_count: usize,
    seq: usize,
    shape: &[i64],
    data: &[f32],
    word_ids: &[Option<u32>],
) -> anyhow::Result<Vec<f32>> {
    let seq_i64 = i64::try_from(seq).unwrap_or(i64::MAX);
    anyhow::ensure!(
        shape == [seq_i64] || shape == [1, seq_i64],
        "compress model `final_scores` shape {shape:?} is not one \
         score per token for a {seq}-token chunk"
    );
    anyhow::ensure!(
        data.len() == seq,
        "compress model `final_scores` has {} scores for a \
         {seq}-token chunk",
        data.len()
    );
    anyhow::ensure!(
        word_ids.len() == seq,
        "tokenizer produced {} word ids for a {seq}-token chunk",
        word_ids.len()
    );
    anyhow::ensure!(
        data.iter().all(|score| score.is_finite()),
        "compress model `final_scores` carries a non-finite score"
    );
    let mut scores = vec![0.0f32; word_count];
    let mut scored = vec![false; word_count];
    for (token, word_id) in word_ids.iter().enumerate() {
        let Some(word) = word_id else { continue };
        let word = *word as usize;
        let (Some(slot), Some(seen)) = (scores.get_mut(word), scored.get_mut(word)) else {
            anyhow::bail!(
                "tokenizer word id {word} is outside the \
                 {word_count}-word chunk"
            );
        };
        *slot = slot.max(data[token]);
        *seen = true;
    }
    let unscored = scored.iter().filter(|seen| !**seen).count();
    anyhow::ensure!(
        unscored == 0,
        "tokenizer scored no token for {unscored} of {word_count} words"
    );
    Ok(scores)
}

/// The Kompress model loaded from operator-named local files: the
/// ONNX model, its `tokenizer.json`, and the ONNX Runtime shared
/// library `ort` loads dynamically. Constructed once at startup;
/// a load failure is a startup error, never a silent fallback,
/// because the operator explicitly configured it.
#[cfg(feature = "compress")]
pub struct Kompress {
    tokenizer: tokenizers::Tokenizer,
    session: std::sync::Mutex<ort::session::Session>,
}

#[cfg(feature = "compress")]
impl Kompress {
    /// Load the model, tokenizer and runtime from local files.
    /// Nothing is fetched: every path must already exist.
    ///
    /// # Errors
    /// A named file is missing, the runtime library will not load,
    /// the tokenizer will not parse, or the model will not build a
    /// session (including a model without the `final_scores` output
    /// the keep decision reads, checked at first inference).
    pub fn load(model: &Path, tokenizer: &Path, onnxruntime: &Path) -> anyhow::Result<Self> {
        use anyhow::Context as _;
        for (what, path) in [
            ("model", model),
            ("tokenizer", tokenizer),
            ("onnxruntime", onnxruntime),
        ] {
            anyhow::ensure!(
                path.is_file(),
                "compress {what} file does not exist: {}",
                path.display()
            );
        }
        // `init_from` must run before any other `ort` call, and the
        // existence check above is what keeps a missing library an
        // error here instead of ort's load-dynamic failure path. The
        // runtime loads once per process: a second server in the
        // same process reuses the committed environment, and naming
        // a different library than the loaded one is an error, not
        // a silent swap.
        static ORT_RUNTIME: std::sync::Mutex<
            Option<(std::path::PathBuf, ort::environment::Environment)>,
        > = std::sync::Mutex::new(None);
        let session = {
            let mut loaded = ORT_RUNTIME
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if loaded.is_none() {
                let env = ort::init_from(onnxruntime)
                    .with_context(|| {
                        format!("loading ONNX Runtime from {}", onnxruntime.display())
                    })?
                    .with_name("bugwarden-compress")
                    .build()
                    .context("initialising ONNX Runtime")?;
                *loaded = Some((onnxruntime.to_path_buf(), env));
            }
            let (loaded_path, env) = loaded.as_ref().expect("just initialised");
            anyhow::ensure!(
                loaded_path == onnxruntime,
                "ONNX Runtime is already loaded from {}; cannot also load {}",
                loaded_path.display(),
                onnxruntime.display()
            );
            ort::session::Session::builder(env)
                .context("building ONNX session")?
                .commit_from_file(model)
                .with_context(|| format!("loading compress model {}", model.display()))?
        };
        let mut tokenizer = tokenizers::Tokenizer::from_file(tokenizer)
            .map_err(|e| anyhow::anyhow!("loading tokenizer {}: {e}", tokenizer.display()))?;
        tokenizer
            .with_truncation(Some(tokenizers::TruncationParams {
                max_length: MAX_SEQ_LEN,
                ..Default::default()
            }))
            .map_err(|e| anyhow::anyhow!("configuring tokenizer truncation: {e}"))?;
        Ok(Self {
            tokenizer,
            session: std::sync::Mutex::new(session),
        })
    }

    /// Score `words` through the model: tokenize pre-split, run the
    /// session, reduce per-token `final_scores` to the max per word.
    /// A chunk tokenizing to the sequence cap may have been truncated
    /// mid-word, so it is split and rescored instead of judged
    /// partially; a single word at the cap is kept unscored.
    fn score_chunk(&self, words: &[&str]) -> anyhow::Result<Vec<f32>> {
        let encoding = self
            .tokenizer
            .encode(
                tokenizers::EncodeInput::Single(tokenizers::InputSequence::from(words.to_vec())),
                true,
            )
            .map_err(|e| anyhow::anyhow!("tokenizing comment text: {e}"))?;
        if encoding.get_ids().len() >= MAX_SEQ_LEN {
            if words.len() == 1 {
                return Ok(vec![1.0]);
            }
            let mid = words.len() / 2;
            let mut scores = self.score_chunk(&words[..mid])?;
            scores.extend(self.score_chunk(&words[mid..])?);
            return Ok(scores);
        }
        let seq = encoding.get_ids().len();
        let ids: Vec<i64> = encoding.get_ids().iter().map(|&id| i64::from(id)).collect();
        let mask: Vec<i64> = encoding
            .get_attention_mask()
            .iter()
            .map(|&m| i64::from(m))
            .collect();
        let input_ids = ort::value::Tensor::from_array(([1usize, seq], ids))?;
        let attention_mask = ort::value::Tensor::from_array(([1usize, seq], mask))?;
        let mut session = self
            .session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let outputs = session.run(ort::inputs![
            "input_ids" => input_ids,
            "attention_mask" => attention_mask
        ])?;
        let (shape, data) = outputs
            .get("final_scores")
            .ok_or_else(|| anyhow::anyhow!("compress model has no `final_scores` output"))?
            .try_extract_tensor::<f32>()?;
        reduce_token_scores(words.len(), seq, shape, data, encoding.get_word_ids())
    }
}

#[cfg(feature = "compress")]
impl WordScorer for Kompress {
    fn score_words(&self, words: &[&str]) -> anyhow::Result<Vec<f32>> {
        self.score_chunk(words)
    }
}

#[cfg(feature = "compress")]
impl CommentCompressor for Kompress {
    fn compress(&self, text: &str) -> anyhow::Result<Option<CompressedText>> {
        compress_with(self, text)
    }
}

/// Build the configured compressor, or `None` when the operator named
/// no model. All three files are named together or not at all: a
/// partial triple is an error here, at the seam itself, never a
/// silently disabled experiment.
///
/// # Errors
/// Only some of the three files are named, files are configured but
/// this binary was built without the `compress` feature, or the
/// model fails to load.
pub fn configured_compressor(
    model: Option<&Path>,
    tokenizer: Option<&Path>,
    onnxruntime: Option<&Path>,
) -> anyhow::Result<Option<std::sync::Arc<dyn CommentCompressor>>> {
    let named = [
        ("model", model.is_some()),
        ("tokenizer", tokenizer.is_some()),
        ("onnxruntime", onnxruntime.is_some()),
    ];
    if named.iter().all(|(_, present)| !present) {
        return Ok(None);
    }
    if named.iter().any(|(_, present)| !present) {
        let missing: Vec<&str> = named
            .iter()
            .filter(|(_, present)| !present)
            .map(|(what, _)| *what)
            .collect();
        anyhow::bail!(
            "compress model, tokenizer and onnxruntime files must be \
             named together; missing: {}",
            missing.join(", ")
        );
    }
    let (Some(model), Some(tokenizer), Some(onnxruntime)) = (model, tokenizer, onnxruntime) else {
        unreachable!("all three named above");
    };
    #[cfg(feature = "compress")]
    {
        Ok(Some(std::sync::Arc::new(Kompress::load(
            model,
            tokenizer,
            onnxruntime,
        )?)))
    }
    #[cfg(not(feature = "compress"))]
    {
        let _ = (model, tokenizer, onnxruntime);
        anyhow::bail!(
            "compress model files are configured, but this binary was built \
             without the `compress` cargo feature"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scorer returning fixed scores, cycling if the chunk is longer.
    struct Fixed(Vec<f32>);

    impl WordScorer for Fixed {
        fn score_words(&self, words: &[&str]) -> anyhow::Result<Vec<f32>> {
            Ok((0..words.len()).map(|i| self.0[i % self.0.len()]).collect())
        }
    }

    /// A scorer that drops everything it is allowed to drop.
    struct DropAll;

    impl WordScorer for DropAll {
        fn score_words(&self, words: &[&str]) -> anyhow::Result<Vec<f32>> {
            Ok(vec![0.0; words.len()])
        }
    }

    fn is_subsequence(kept: &[&str], words: &[&str]) -> bool {
        let mut rest = words.iter();
        kept.iter()
            .all(|word| rest.any(|candidate| candidate == word))
    }

    #[test]
    fn must_keep_pins_ids_urls_numbers_versions_paths_and_negations() {
        for word in [
            "1234567",
            "bug#1234567",
            "#1234567",
            "https://bugzilla.example.com/show_bug.cgi?id=7",
            "www.example.com",
            "42",
            "3.14",
            "v1.2.3",
            "0xdeadbeef",
            "/usr/lib64/libonnxruntime.so.1",
            "crates/bugwarden/src/server.rs",
            "main.rs",
            "user@example.com",
            "not",
            "NOT",
            "(never)",
            "don't",
            "don’t",
            "can’t",
            "won’t",
            "isn’t",
            "‘never’",
            "couldn't",
            "haven't",
            "nothing",
            "shan’t",
            "needn't",
            "no-one",
            "without",
            "cannot",
        ] {
            assert!(is_must_keep(word), "{word} must be kept");
        }
        for word in ["the", "quick", "brown", "fox.", "however,", "reproduces"] {
            assert!(!is_must_keep(word), "{word} is droppable prose");
        }
    }

    #[test]
    fn drop_all_keeps_only_must_keep_words_in_order() {
        let text = "the fix for bug 1234567 does not work on \
                    https://example.com/x since version 1.2.3 landed";
        let out = compress_with(&DropAll, text)
            .expect("fake scorer")
            .expect("words were dropped");
        assert_eq!(
            out.text, "1234567 not https://example.com/x 1.2.3",
            "only the must-keep words survive a drop-everything model"
        );
        assert_eq!(out.original_chars, text.chars().count());
        assert_eq!(out.kept_chars, out.text.chars().count());
    }

    #[test]
    fn output_is_always_a_subsequence_of_the_input_words() {
        // Deterministic pseudo-random scores over a mixed vocabulary:
        // whatever the model scores, the output words are input words
        // at increasing indices, and every must-keep word is present.
        let vocab = [
            "the", "crash", "happens", "when", "opening", "42", "tabs", "not", "fixed", "in",
            "main.rs", "however", "users", "report", "it", "daily",
        ];
        let words: Vec<&str> = (0..500).map(|i| vocab[i % vocab.len()]).collect();
        let text = words.join(" ");
        let mut state = 0x1234_5678u32;
        let scores: Vec<f32> = (0..words.len())
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 8) as f32 / (1u32 << 24) as f32
            })
            .collect();
        struct Scored(Vec<f32>);
        impl WordScorer for Scored {
            fn score_words(&self, chunk: &[&str]) -> anyhow::Result<Vec<f32>> {
                // Chunks are scored in order; the fake hands back the
                // next slice by tracking its offset in a cell-free way:
                // scores repeat per chunk position, which is enough to
                // exercise the subsequence property.
                Ok(self.0[..chunk.len()].to_vec())
            }
        }
        let out = compress_with(&Scored(scores), &text)
            .expect("fake scorer")
            .expect("some words dropped");
        let kept: Vec<&str> = out.text.split_whitespace().collect();
        assert!(
            is_subsequence(&kept, &words),
            "kept words are a subsequence"
        );
        for word in ["42", "not", "main.rs"] {
            assert!(kept.contains(&word), "must-keep {word} survives");
        }
    }

    #[test]
    fn nothing_dropped_serves_the_original_unchanged() {
        let text = "every  word   stays exactly as written";
        let out = compress_with(&Fixed(vec![1.0]), text).expect("fake scorer");
        assert_eq!(out, None, "no drop, no marker, original bytes served");
    }

    #[test]
    fn threshold_is_strict_and_must_keep_overrides_it() {
        let words = ["edge", "above", "7"];
        assert_eq!(
            kept_indices(&words, &[0.5, 0.51, 0.0]),
            vec![1, 2],
            "0.5 drops, above keeps, must-keep ignores its score"
        );
    }

    #[test]
    fn misaligned_scores_keep_everything() {
        let words = ["one", "two", "three"];
        assert_eq!(kept_indices(&words, &[0.0]), vec![0, 1, 2]);
    }

    #[test]
    fn non_finite_scores_keep_everything() {
        let words = ["one", "two", "three"];
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(
                kept_indices(&words, &[0.0, bad, 0.0]),
                vec![0, 1, 2],
                "a {bad} score must not drop words it did not judge"
            );
        }
    }

    #[test]
    fn partially_configured_compressor_is_an_error() {
        for (model, tokenizer, runtime) in [
            (Some("model.onnx"), None, None),
            (None, Some("tokenizer.json"), None),
            (None, None, Some("libonnxruntime.so")),
            (Some("model.onnx"), Some("tokenizer.json"), None),
        ] {
            let err = match configured_compressor(
                model.map(Path::new),
                tokenizer.map(Path::new),
                runtime.map(Path::new),
            ) {
                Ok(_) => panic!("partial compress configuration must refuse"),
                Err(err) => err,
            };
            assert!(
                err.to_string().contains("named together"),
                "partial configuration names the rule: {err}"
            );
        }
    }

    #[test]
    fn empty_and_single_word_texts_are_untouched() {
        assert_eq!(compress_with(&DropAll, "").expect("fake"), None);
        assert_eq!(compress_with(&DropAll, "hello").expect("fake"), None);
    }

    #[test]
    fn token_scores_reduce_to_the_max_per_word() {
        let scores = reduce_token_scores(
            2,
            4,
            &[1, 4],
            &[0.9, 0.2, 0.7, 0.1],
            &[None, Some(0), Some(0), Some(1)],
        )
        .expect("aligned scores reduce");
        assert_eq!(scores, vec![0.7, 0.1]);
    }

    #[test]
    fn misaligned_token_scores_are_an_error_not_a_cut() {
        // Short output: unscored words must not default to dropped.
        assert!(
            reduce_token_scores(2, 3, &[1, 3], &[0.9, 0.9], &[None, Some(0), Some(1)]).is_err(),
            "short final_scores refuses"
        );
        // Long output and wrong shape refuse the same way.
        assert!(
            reduce_token_scores(1, 2, &[1, 2], &[0.9, 0.9, 0.9], &[Some(0), Some(0)]).is_err(),
            "long final_scores refuses"
        );
        assert!(
            reduce_token_scores(1, 2, &[2, 1], &[0.9, 0.9], &[Some(0), Some(0)]).is_err(),
            "transposed final_scores refuses"
        );
        // Non-finite scores refuse.
        assert!(
            reduce_token_scores(1, 1, &[1], &[f32::NAN], &[Some(0)]).is_err(),
            "NaN final_scores refuses"
        );
        // A word no token scored refuses, as does a word id
        // outside the chunk.
        assert!(
            reduce_token_scores(2, 1, &[1], &[0.9], &[Some(0)]).is_err(),
            "unscored word refuses"
        );
        assert!(
            reduce_token_scores(1, 1, &[1], &[0.9], &[Some(7)]).is_err(),
            "out-of-chunk word id refuses"
        );
    }

    #[test]
    fn unconfigured_compressor_is_none() {
        let none = configured_compressor(None, None, None).expect("unconfigured");
        assert!(none.is_none(), "no model named, no compressor");
    }

    /// Live-model smoke: the real Kompress files, named by the
    /// operator running it. Ignored by default — the model is
    /// hundreds of megabytes and is never downloaded by a test.
    #[cfg(feature = "compress")]
    #[test]
    #[ignore = "needs local Kompress files in BUGWARDEN_COMPRESS_TEST_*"]
    fn live_kompress_model_compresses_and_keeps_must_keep() {
        let model = std::env::var("BUGWARDEN_COMPRESS_TEST_MODEL").expect("model path");
        let tokenizer = std::env::var("BUGWARDEN_COMPRESS_TEST_TOKENIZER").expect("tokenizer path");
        let runtime =
            std::env::var("BUGWARDEN_COMPRESS_TEST_ONNXRUNTIME").expect("onnxruntime path");
        let kompress = Kompress::load(
            Path::new(&model),
            Path::new(&tokenizer),
            Path::new(&runtime),
        )
        .expect("operator model files load");
        let _second = Kompress::load(
            Path::new(&model),
            Path::new(&tokenizer),
            Path::new(&runtime),
        )
        .expect("a second load reuses the loaded runtime");
        let text = "I looked into this again this morning and I think the crash in main.rs does not happen on build 42 any more, although                     several people reported that it still happens sometimes                     when they open a very large number of tabs at once and then wait for a while before doing anything else at all";
        let out = kompress
            .compress(text)
            .expect("inference succeeds")
            .expect("the model drops some prose");
        let kept: Vec<&str> = out.text.split_whitespace().collect();
        let words: Vec<&str> = text.split_whitespace().collect();
        assert!(is_subsequence(&kept, &words), "subsequence: {}", out.text);
        for word in ["main.rs", "not", "42"] {
            assert!(kept.contains(&word), "must-keep {word} in {}", out.text);
        }
        assert!(out.kept_chars < out.original_chars);
        println!(
            "live kompress: {} -> {} chars: {}",
            out.original_chars, out.kept_chars, out.text
        );
    }

    #[cfg(not(feature = "compress"))]
    #[test]
    fn configured_files_without_the_feature_are_a_startup_error() {
        let err = match configured_compressor(
            Some(Path::new("model.onnx")),
            Some(Path::new("tokenizer.json")),
            Some(Path::new("libonnxruntime.so")),
        ) {
            Ok(_) => panic!("feature off must refuse, not silently ignore"),
            Err(err) => err,
        };
        assert!(err.to_string().contains("compress"), "{err}");
    }
}
