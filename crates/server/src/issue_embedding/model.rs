use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Once,
};

use fastembed::{
    InitOptionsUserDefined, OutputKey, Pooling, QuantizationMode, TextEmbedding, TokenizerFiles,
    UserDefinedEmbeddingModel,
};
use ort::session::builder::AutoDevicePolicy;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokenizers::{Encoding, Tokenizer};

use super::EmbeddingError;

const MAX_TOKENS: usize = 2048;
const OVERLAP: usize = 128;
pub(crate) const DIMENSIONS: usize = 384;
const MODEL_FILE: &str = "onnx/model_quint8_avx2.onnx";
const PINS: &str = include_str!("../../../../assets/issue-embedding.json");

#[derive(Deserialize)]
struct Pins {
    model_files: BTreeMap<String, String>,
    model_license: LicensePins,
    runtime: RuntimePins,
}

#[derive(Deserialize)]
struct LicensePins {
    sha256: String,
}

#[derive(Deserialize)]
struct RuntimePins {
    version: String,
    platforms: BTreeMap<String, RuntimePlatform>,
}

#[derive(Deserialize)]
struct RuntimePlatform {
    library: String,
    files: BTreeMap<String, (String, String)>,
}

fn platform_key() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

pub(super) fn packaged_files() -> anyhow::Result<Option<BTreeMap<String, String>>> {
    let Pins {
        mut model_files,
        model_license,
        mut runtime,
    } = serde_json::from_str(PINS)?;
    let Some(platform) = runtime.platforms.remove(&platform_key()) else {
        return Ok(None);
    };
    model_files.insert("MODEL-LICENSE".into(), model_license.sha256);
    model_files.extend(
        platform
            .files
            .into_iter()
            .map(|(name, (_, digest))| (name, digest)),
    );
    Ok(Some(model_files))
}

pub(super) fn fingerprint() -> String {
    let pins: Pins = serde_json::from_str(PINS).expect("checked-in embedding pins");
    let mut fingerprint = Sha256::new();
    // Changing packing or inference behavior requires updating its format
    // version. The file hashes make changing the model or tokenizer automatic.
    fingerprint.update(format!(
        "last_hidden_state/cls/l2/native-f32/{DIMENSIONS}/{MAX_TOKENS}/{OVERLAP}/dynamic-single-input/format-1"
    ));
    fingerprint.update(pins.runtime.version);
    for name in [
        MODEL_FILE,
        "tokenizer.json",
        "config.json",
        "special_tokens_map.json",
        "tokenizer_config.json",
    ] {
        fingerprint.update(&pins.model_files[name]);
    }
    format!("{:x}", fingerprint.finalize())
}

pub(super) struct Model(TextEmbedding);

impl Model {
    pub(super) fn open(directory: &Path, threads: usize) -> Result<Self, EmbeddingError> {
        let pins: Pins = serde_json::from_str(PINS).map_err(model_error)?;
        let platform = platform_key();
        let runtime = pins
            .runtime
            .platforms
            .get(&platform)
            .ok_or_else(|| model_error(format!("No packaged ONNX Runtime for {platform}")))?;
        let directory = directory.canonicalize().map_err(|error| {
            model_error(format!(
                "Vector search assets at {}: {error}",
                directory.display()
            ))
        })?;
        let library = directory.join(&runtime.library);
        let (_, digest) = &runtime.files[&runtime.library];
        read_verified(&library, digest)?;
        let environment = ort::init_from(&library)
            .map_err(model_error)?
            .with_telemetry(false)
            .build()
            .map_err(model_error)?;
        let read_model_file = |name: &str| {
            let digest = pins
                .model_files
                .get(name)
                .ok_or_else(|| model_error(name))?;
            read_verified(&directory.join(name), digest)
        };
        let tokenizer = TokenizerFiles {
            tokenizer_file: read_model_file("tokenizer.json")?,
            config_file: read_model_file("config.json")?,
            special_tokens_map_file: read_model_file("special_tokens_map.json")?,
            tokenizer_config_file: read_model_file("tokenizer_config.json")?,
        };
        let mut source = UserDefinedEmbeddingModel::new(read_model_file(MODEL_FILE)?, tokenizer)
            .with_quantization(QuantizationMode::Dynamic)
            .with_pooling(Pooling::Cls);
        source.output_key = Some(OutputKey::ByName("last_hidden_state"));
        let options = InitOptionsUserDefined::new()
            .with_environment(environment)
            .with_max_length(MAX_TOKENS)
            .with_intra_threads(threads)
            .with_auto_device(AutoDevicePolicy::PreferCPU)
            .with_session_config("session.intra_op.allow_spinning", "0")
            .with_session_config("session.inter_op.allow_spinning", "0");

        // Tokenizers otherwise initializes a process-wide Rayon pool. All
        // tokenization and inference belong on the dedicated worker.
        static TOKENIZER_THREADS: Once = Once::new();
        TOKENIZER_THREADS.call_once(|| tokenizers::utils::parallelism::set_parallelism(false));
        let mut model =
            TextEmbedding::try_new_from_user_defined(source, options).map_err(model_error)?;
        model.tokenizer.with_truncation(None).map_err(model_error)?;
        Ok(Self(model))
    }

    pub(super) fn chunks(
        &self,
        title: &str,
        description: &str,
    ) -> Result<Vec<String>, EmbeddingError> {
        chunks(&self.0.tokenizer, title, description)
    }

    pub(super) fn query(&mut self, query: &str) -> Result<Vec<u8>, EmbeddingError> {
        if query.trim().is_empty() || encode(&self.0.tokenizer, query, true)?.len() > MAX_TOKENS {
            return Err(EmbeddingError::InvalidQuery);
        }
        self.embed(query)
    }

    pub(super) fn embed(&mut self, text: &str) -> Result<Vec<u8>, EmbeddingError> {
        // Dynamic quantization derives its activation ranges from the input
        // batch. Use batch size one for both documents and queries.
        let result = self.0.embed([text], Some(1)).map_err(model_error)?;
        let vector = result
            .first()
            .ok_or_else(|| model_error("No model output"))?;
        let squared_norm: f32 = vector.iter().map(|value| value * value).sum();
        if vector.len() != DIMENSIONS
            || !squared_norm.is_finite()
            || (squared_norm - 1.0).abs() > 0.001
        {
            return Err(model_error(
                "Expected a finite, normalized 384-dimensional vector",
            ));
        }
        // sqlite-vec interprets each BLOB as a native-endian float32 array.
        Ok(vector
            .iter()
            .flat_map(|value| value.to_ne_bytes())
            .collect())
    }
}

pub(super) fn smoke() -> anyhow::Result<()> {
    let mut model = Model::open(&asset_directory()?, 1)?;
    let query = model.query("What is the tallest mountain in Japan?")?;
    let related = model.query("富士山は、標高3776 mで日本最高峰の山である。")?;
    let unrelated = model.query("Berlin ist die Hauptstadt der Bundesrepublik Deutschland.")?;
    let dot = |candidate: &[u8]| {
        query
            .chunks_exact(4)
            .zip(candidate.chunks_exact(4))
            .map(|(query, candidate)| {
                f32::from_ne_bytes(query.try_into().unwrap())
                    * f32::from_ne_bytes(candidate.try_into().unwrap())
            })
            .sum::<f32>()
    };
    anyhow::ensure!(
        dot(&related) > dot(&unrelated),
        "Cross-language embedding check failed"
    );
    Ok(())
}

pub(super) fn asset_directory() -> Result<PathBuf, EmbeddingError> {
    if let Some(directory) = std::env::var_os("LVK_EMBEDDING_ASSETS_DIR") {
        return Ok(directory.into());
    }
    let exe = std::env::current_exe().map_err(model_error)?;
    Ok(exe.with_file_name("issue-embedding"))
}

fn read_verified(path: &Path, expected: &str) -> Result<Vec<u8>, EmbeddingError> {
    let bytes = fs::read(path).map_err(|err| model_error(format!("{}: {err}", path.display())))?;
    if format!("{:x}", Sha256::digest(&bytes)) != expected {
        return Err(model_error(format!(
            "Checksum mismatch for {}",
            path.display()
        )));
    }
    Ok(bytes)
}

fn model_error(error: impl std::fmt::Display) -> EmbeddingError {
    EmbeddingError::Model(error.to_string())
}

fn encode(tokenizer: &Tokenizer, text: &str, special: bool) -> Result<Encoding, EmbeddingError> {
    tokenizer.encode(text, special).map_err(model_error)
}

fn combined(title: &str, description: &str) -> String {
    if title.is_empty() || description.is_empty() {
        format!("{title}{description}")
    } else {
        format!("{title}\n\n{description}")
    }
}

fn chunks(
    tokenizer: &Tokenizer,
    title: &str,
    description: &str,
) -> Result<Vec<String>, EmbeddingError> {
    let full = combined(title, description);
    if encode(tokenizer, &full, true)?.len() <= MAX_TOKENS {
        return Ok(vec![full]);
    }

    let mut result = Vec::new();
    let mut prefix = title;
    let title_tokens = encode(tokenizer, &combined(title, "x"), true)?.len();
    if title_tokens > MAX_TOKENS - 2 * OVERLAP {
        // Preserve the whole exceptional title in independent windows. Use
        // its beginning as context in every body window, leaving room to
        // advance the body past the overlap.
        append_windows(tokenizer, "", title, &mut result)?;
        let offsets = encode(tokenizer, title, false)?;
        if description.is_empty() {
            return Ok(result);
        }
        prefix = &title[..token_boundary(title, offsets.get_offsets(), MAX_TOKENS / 2)];
    }
    if !description.is_empty() {
        append_windows(tokenizer, prefix, description, &mut result)?;
    }
    Ok(result)
}

fn token_boundary(text: &str, offsets: &[(usize, usize)], index: usize) -> usize {
    let mut byte = offsets.get(index).map_or(text.len(), |&(start, _)| start);
    while !text.is_char_boundary(byte) {
        byte -= 1;
    }
    byte
}

fn append_windows(
    tokenizer: &Tokenizer,
    title: &str,
    text: &str,
    chunks: &mut Vec<String>,
) -> Result<(), EmbeddingError> {
    let input = encode(tokenizer, text, false)?;
    let offsets = input.get_offsets();
    let context_len = encode(tokenizer, &combined(title, "x"), true)?.len() - 1;
    let window = MAX_TOKENS.saturating_sub(context_len);
    let mut start_token = 0;
    let mut start_byte = 0;
    loop {
        let mut end_token = (start_token + window).min(offsets.len());
        loop {
            let end_byte = token_boundary(text, offsets, end_token);
            let chunk = combined(title, &text[start_byte..end_byte]);
            let len = encode(tokenizer, &chunk, true)?.len();
            if len <= MAX_TOKENS {
                chunks.push(chunk);
                break;
            }
            // A cut can change BPE segmentation. Re-encode the actual input
            // with its title and special tokens, shrinking until it fits.
            end_token = end_token.saturating_sub(len - MAX_TOKENS);
            if end_token <= start_token + OVERLAP {
                return Err(model_error(
                    "Tokenizer could not fit a progress-making window",
                ));
            }
        }
        if end_token == offsets.len() {
            return Ok(());
        }
        start_token = end_token - OVERLAP;
        start_byte = token_boundary(text, offsets, start_token);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires the pinned model and native runtime in LVK_EMBEDDING_ASSETS_DIR"]
    fn official_model_checks_batch_and_chunk_boundaries() {
        let assets = asset_directory().unwrap();
        let mut model = Model::open(&assets, 2).unwrap();
        let short = "日本で一番高い山は何ですか？";
        let long = "The history of databases and the SQLite query planner. ".repeat(64);
        let query = model.query(short).unwrap();
        let document = model.embed(&model.chunks(short, "").unwrap()[0]).unwrap();
        assert_eq!(query, document);
        let paired = model.0.embed([short, &long], None).unwrap();
        let paired_bytes: Vec<u8> = paired[0]
            .iter()
            .flat_map(|value| value.to_ne_bytes())
            .collect();
        assert_ne!(
            query, paired_bytes,
            "dynamic quantization must run with one input"
        );
        assert_eq!(model.query(short).unwrap(), query);

        let format_lines = |prefix: &str, n| {
            (0..n)
                .map(|i| format!("{prefix}{i:04}終 👩‍💻\n"))
                .collect::<String>()
        };
        let title = format_lines("表題", 400);
        let description = format_lines("本文", 500);
        let chunks = model.chunks(&title, &description).unwrap();
        assert_eq!(model.chunks(&title, &description).unwrap(), chunks);
        assert!(chunks.len() > 2);
        for chunk in &chunks {
            assert!(encode(&model.0.tokenizer, chunk, true).unwrap().len() <= MAX_TOKENS);
            if chunk.contains("本文") {
                assert!(chunk.starts_with("表題0000終"));
            }
        }
        for (prefix, count) in [("表題", 400), ("本文", 500)] {
            for i in 0..count {
                let marker = format!("{prefix}{i:04}終");
                assert!(
                    chunks.iter().any(|chunk| chunk.contains(&marker)),
                    "missing {marker}"
                );
            }
        }
        let probe = " test".repeat(MAX_TOKENS);
        let n = encode(&model.0.tokenizer, &probe, true).unwrap().len();
        assert!(n > MAX_TOKENS);
        assert!(matches!(
            model.query(&probe),
            Err(EmbeddingError::InvalidQuery)
        ));
        assert!(matches!(
            model.query(" \t\n"),
            Err(EmbeddingError::InvalidQuery)
        ));
        assert!(model.query(&" test".repeat(MAX_TOKENS - 2)).is_ok());
    }
}
