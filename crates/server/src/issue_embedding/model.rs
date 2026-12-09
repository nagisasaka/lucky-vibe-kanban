use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    sync::Once,
};

use ort::{
    environment::Environment,
    session::{
        RunOptions, Session,
        builder::{AutoDevicePolicy, GraphOptimizationLevel},
    },
    value::Tensor,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokenizers::{Encoding, Tokenizer};

use super::EmbeddingError;

const MAX_TOKENS: usize = 2048;
const OVERLAP: usize = 128;
pub(crate) const DIMENSIONS: usize = 384;
const MODEL_FILE: &str = "onnx/model_quint8_avx2.onnx";
const OUTPUT_NAME: &str = "last_hidden_state";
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
        "last_hidden_state/cls/l2/native-f32/{DIMENSIONS}/{MAX_TOKENS}/{OVERLAP}/dynamic-single-input/independent-issue-documents/format-2"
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

pub(super) struct Model {
    tokenizer: Tokenizer,
    session: Session,
    run_options: RunOptions,
    needs_token_type_ids: bool,
}

impl Model {
    pub(super) fn open(directory: &Path, threads: usize) -> Result<Self, EmbeddingError> {
        let pins: Pins = serde_json::from_str(PINS).map_err(model_error)?;
        let directory = directory.canonicalize().map_err(|error| {
            model_error(format!(
                "Vector search assets at {}: {error}",
                directory.display()
            ))
        })?;
        let environment = open_environment(&directory, &pins.runtime)?;
        Self::load(&directory, &pins, &environment, threads)
    }

    fn load(
        directory: &Path,
        pins: &Pins,
        environment: &Environment,
        threads: usize,
    ) -> Result<Self, EmbeddingError> {
        for name in [
            "config.json",
            "special_tokens_map.json",
            "tokenizer_config.json",
        ] {
            verify_file(&directory.join(name), &pins.model_files[name])?;
        }
        let read_model_file =
            |name: &str| read_verified(&directory.join(name), &pins.model_files[name]);

        // Tokenizers otherwise initializes a process-wide Rayon pool. All
        // tokenization and inference belong on the dedicated worker.
        static TOKENIZER_THREADS: Once = Once::new();
        TOKENIZER_THREADS.call_once(|| tokenizers::utils::parallelism::set_parallelism(false));

        // The pinned tokenizer.json already defines the same padding and special
        // tokens as the auxiliary files. Query and chunking enforce the limit.
        let mut tokenizer =
            Tokenizer::from_bytes(read_model_file("tokenizer.json")?).map_err(model_error)?;
        tokenizer.with_truncation(None).map_err(model_error)?;
        let session = Session::builder(environment)
            .map_err(model_error)?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(model_error)?
            .with_intra_threads(threads)
            .map_err(model_error)?
            .with_config_entry("session.intra_op.allow_spinning", "0")
            .map_err(model_error)?
            .with_config_entry("session.inter_op.allow_spinning", "0")
            .map_err(model_error)?
            .with_auto_device(AutoDevicePolicy::PreferCPU)
            .map_err(model_error)?
            .commit_from_memory(&read_model_file(MODEL_FILE)?)
            .map_err(model_error)?;
        let needs_token_type_ids = session
            .inputs()
            .iter()
            .any(|input| input.name() == "token_type_ids");
        let mut run_options = RunOptions::new().map_err(model_error)?;
        run_options
            .set("memory.enable_memory_arena_shrinkage", "cpu:0")
            .map_err(model_error)?;
        Ok(Self {
            tokenizer,
            session,
            run_options,
            needs_token_type_ids,
        })
    }

    pub(super) fn chunks(&self, text: &str) -> Result<Vec<String>, EmbeddingError> {
        chunks(&self.tokenizer, text)
    }

    pub(super) fn query(&mut self, query: &str) -> Result<Vec<u8>, EmbeddingError> {
        if query.trim().is_empty() || encode(&self.tokenizer, query, true)?.len() > MAX_TOKENS {
            return Err(EmbeddingError::InvalidQuery);
        }
        self.embed(query)
    }

    pub(super) fn embed(&mut self, text: &str) -> Result<Vec<u8>, EmbeddingError> {
        // Dynamic quantization derives its activation ranges from the input
        // batch. Use batch size one for both documents and queries.
        let input = encode(&self.tokenizer, text, true)?;
        let tensor = |values: &[u32]| {
            let values: Vec<i64> = values.iter().copied().map(i64::from).collect();
            Tensor::from_array(([1, input.len()], values)).map_err(model_error)
        };
        let mut inputs = ort::inputs![
            "input_ids" => tensor(input.get_ids())?,
            "attention_mask" => tensor(input.get_attention_mask())?,
        ];
        if self.needs_token_type_ids {
            inputs.push((
                "token_type_ids".into(),
                tensor(input.get_type_ids())?.into(),
            ));
        }
        let outputs = self
            .session
            .run_with_options(inputs, &self.run_options)
            .map_err(model_error)?;
        let (shape, values) = outputs
            .get(OUTPUT_NAME)
            .ok_or_else(|| model_error(format!("Missing model output {OUTPUT_NAME}")))?
            .try_extract_tensor::<f32>()
            .map_err(model_error)?;
        if !matches!(&shape[..], [1, tokens, width] if *tokens > 0 && *width == DIMENSIONS as i64) {
            return Err(model_error(format!(
                "Unexpected {OUTPUT_NAME} shape {shape:?}"
            )));
        }
        // CLS pooling selects the first token. Match fastembed 7.8's f32 L2
        // normalization, including its epsilon, for the existing index.
        let cls = &values[..DIMENSIONS];
        let norm = cls.iter().map(|value| value * value).sum::<f32>().sqrt() + 1e-12;
        let vector: Vec<_> = cls.iter().map(|value| value / norm).collect();
        let squared_norm: f32 = vector.iter().map(|value| value * value).sum();
        if !squared_norm.is_finite() || (squared_norm - 1.0).abs() > 0.001 {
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

fn open_environment(
    directory: &Path,
    runtime: &RuntimePins,
) -> Result<Environment, EmbeddingError> {
    let platform = platform_key();
    let runtime = runtime
        .platforms
        .get(&platform)
        .ok_or_else(|| model_error(format!("No packaged ONNX Runtime for {platform}")))?;
    let library = directory.join(&runtime.library);
    let (_, digest) = &runtime.files[&runtime.library];
    verify_file(&library, digest)?;
    ort::init_from(&library)
        .map_err(model_error)?
        .with_telemetry(false)
        .build()
        .map_err(model_error)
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
    check_digest(path, expected, Sha256::digest(&bytes))?;
    Ok(bytes)
}

fn verify_file(path: &Path, expected: &str) -> Result<(), EmbeddingError> {
    let mut hash = Sha256::new();
    fs::File::open(path)
        .and_then(|mut file| io::copy(&mut file, &mut hash))
        .map_err(|err| model_error(format!("{}: {err}", path.display())))?;
    check_digest(path, expected, hash.finalize())
}

fn check_digest(
    path: &Path,
    expected: &str,
    digest: impl std::fmt::LowerHex,
) -> Result<(), EmbeddingError> {
    if format!("{digest:x}") != expected {
        return Err(model_error(format!(
            "Checksum mismatch for {}",
            path.display()
        )));
    }
    Ok(())
}

fn model_error(error: impl std::fmt::Display) -> EmbeddingError {
    EmbeddingError::Model(error.to_string())
}

fn encode(tokenizer: &Tokenizer, text: &str, special: bool) -> Result<Encoding, EmbeddingError> {
    tokenizer.encode(text, special).map_err(model_error)
}

fn token_boundary(text: &str, offsets: &[(usize, usize)], index: usize) -> usize {
    let mut byte = offsets.get(index).map_or(text.len(), |&(start, _)| start);
    while !text.is_char_boundary(byte) {
        byte -= 1;
    }
    byte
}

fn chunks(tokenizer: &Tokenizer, text: &str) -> Result<Vec<String>, EmbeddingError> {
    if encode(tokenizer, text, true)?.len() <= MAX_TOKENS {
        return Ok(vec![text.to_owned()]);
    }
    let input = encode(tokenizer, text, false)?;
    let offsets = input.get_offsets();
    let special_tokens = encode(tokenizer, "", true)?.len();
    let window = MAX_TOKENS.saturating_sub(special_tokens);
    let mut result = Vec::new();
    let mut start_token = 0;
    let mut start_byte = 0;
    loop {
        let mut end_token = (start_token + window).min(offsets.len());
        loop {
            let end_byte = token_boundary(text, offsets, end_token);
            let chunk = &text[start_byte..end_byte];
            let len = encode(tokenizer, chunk, true)?.len();
            if len <= MAX_TOKENS {
                result.push(chunk.to_owned());
                break;
            }
            // A cut can change BPE segmentation. Re-encode the actual input
            // with its special tokens, shrinking until it fits.
            end_token = end_token.saturating_sub(len - MAX_TOKENS);
            if end_token <= start_token + OVERLAP {
                return Err(model_error(
                    "Tokenizer could not fit a progress-making window",
                ));
            }
        }
        if end_token == offsets.len() {
            return Ok(result);
        }
        start_token = end_token - OVERLAP;
        start_byte = token_boundary(text, offsets, start_token);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use fastembed::{
        InitOptionsUserDefined, OutputKey, Pooling, QuantizationMode, TextEmbedding,
        TokenizerFiles, UserDefinedEmbeddingModel,
    };

    use super::*;

    fn check_chunk_boundaries(model: &mut Model) {
        let short = "日本で一番高い山は何ですか？";
        let query = model.query(short).unwrap();
        let document = model.embed(&model.chunks(short).unwrap()[0]).unwrap();
        assert_eq!(query, document);

        let format_lines = |prefix: &str, n| {
            (0..n)
                .map(|i| format!("{prefix}{i:04}終 👩‍💻\n"))
                .collect::<String>()
        };
        for (prefix, count, excluded) in [("表題", 400, "本文"), ("本文", 500, "表題")] {
            let text = format_lines(prefix, count);
            let chunks = model.chunks(&text).unwrap();
            assert_eq!(model.chunks(&text).unwrap(), chunks);
            assert!(chunks.len() > 1);
            for chunk in &chunks {
                assert!(encode(&model.tokenizer, chunk, true).unwrap().len() <= MAX_TOKENS);
                assert!(!chunk.contains(excluded));
            }
            for i in 0..count {
                let marker = format!("{prefix}{i:04}終");
                assert!(
                    chunks.iter().any(|chunk| chunk.contains(&marker)),
                    "missing {marker}"
                );
            }
        }
        let probe = " test".repeat(MAX_TOKENS);
        let n = encode(&model.tokenizer, &probe, true).unwrap().len();
        assert!(n > MAX_TOKENS);
        assert!(matches!(
            model.query(&probe),
            Err(EmbeddingError::InvalidQuery)
        ));
        assert!(matches!(
            model.query(" \t\n"),
            Err(EmbeddingError::InvalidQuery)
        ));
    }

    #[test]
    #[ignore = "requires the pinned model and native runtime in LVK_EMBEDDING_ASSETS_DIR"]
    fn official_model_matches_fastembed() {
        const ABS_TOLERANCE: f32 = 1e-6;
        let assets = asset_directory().unwrap().canonicalize().unwrap();
        let pins: Pins = serde_json::from_str(PINS).unwrap();
        let environment = open_environment(&assets, &pins.runtime).unwrap();
        let mut model = Model::load(&assets, &pins, &environment, 1).unwrap();
        let short = "日本で一番高い山は何ですか？ [MASK]";
        let long = " test".repeat(MAX_TOKENS - 2);
        assert_eq!(
            encode(&model.tokenizer, &long, true).unwrap().len(),
            MAX_TOKENS
        );

        let short_vector = model.query(short).unwrap();
        let long_vector = measure_long_run("LVK ORT", || model.embed(&long).unwrap());
        assert_eq!(model.query(short).unwrap(), short_vector);
        check_chunk_boundaries(&mut model);
        // ORT allows one environment per process. Keep only one session
        // resident at a time for the memory comparison.
        drop(model);

        let mut reference = open_fastembed_reference(&assets, environment);
        let short_expected = reference.embed([short], Some(1)).unwrap().remove(0);
        let long_expected = measure_long_run("fastembed", || {
            reference.embed([long.as_str()], Some(1)).unwrap().remove(0)
        });
        for (label, actual, expected) in [
            ("short", short_vector, short_expected),
            ("2048 tokens", long_vector, long_expected),
        ] {
            assert_eq!(actual.len(), DIMENSIONS * size_of::<f32>());
            assert_eq!(expected.len(), DIMENSIONS);
            let max_difference = actual
                .chunks_exact(size_of::<f32>())
                .zip(expected)
                .map(|(bytes, expected)| {
                    let difference =
                        (f32::from_ne_bytes(bytes.try_into().unwrap()) - expected).abs();
                    assert!(
                        difference <= ABS_TOLERANCE,
                        "{label}: difference {difference} exceeds {ABS_TOLERANCE}"
                    );
                    difference
                })
                .fold(0.0, f32::max);
            eprintln!("{label}: maximum absolute difference {max_difference}");
        }
    }

    // This is the previous production inference path, used as the index
    // compatibility oracle and as the CPU arena retention baseline.
    fn open_fastembed_reference(assets: &Path, environment: Environment) -> TextEmbedding {
        let read = |name| fs::read(assets.join(name)).unwrap();
        let tokenizer = TokenizerFiles {
            tokenizer_file: read("tokenizer.json"),
            config_file: read("config.json"),
            special_tokens_map_file: read("special_tokens_map.json"),
            tokenizer_config_file: read("tokenizer_config.json"),
        };
        let mut source = UserDefinedEmbeddingModel::new(read(MODEL_FILE), tokenizer)
            .with_quantization(QuantizationMode::Dynamic)
            .with_pooling(Pooling::Cls);
        source.output_key = Some(OutputKey::ByName("last_hidden_state"));
        let options = InitOptionsUserDefined::new()
            .with_environment(environment)
            .with_max_length(MAX_TOKENS)
            .with_intra_threads(1)
            .with_auto_device(AutoDevicePolicy::PreferCPU)
            .with_session_config("session.intra_op.allow_spinning", "0")
            .with_session_config("session.inter_op.allow_spinning", "0");
        let mut model = TextEmbedding::try_new_from_user_defined(source, options).unwrap();
        model.tokenizer.with_truncation(None).unwrap();
        model
    }

    fn measure_long_run<T>(label: &str, run: impl FnOnce() -> T) -> T {
        // Read RSS while the session remains live, on both sides of inference.
        let rss = || {
            fs::read_to_string("/proc/self/smaps_rollup")
                .ok()
                .and_then(|stats| {
                    stats
                        .lines()
                        .find(|line| line.starts_with("Rss:"))
                        .map(str::to_owned)
                })
        };
        eprintln!("{label}: before 2048 tokens, {:?}", rss());
        let start = Instant::now();
        let vector = run();
        let elapsed = start.elapsed();
        eprintln!(
            "{label}: after 2048 tokens, {:?}, elapsed {elapsed:?}",
            rss(),
        );
        vector
    }
}
