//! Feature-gated embedded Tier 1 `candle` `ModernBERT` zero-shot NLI classifier.

use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use candle_core::{DType, Device, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::modernbert::{self, ModernBertForSequenceClassification};
use thiserror::Error;
use tokenizers::{EncodeOptions, PaddingParams, Tokenizer, TruncationParams};

use crate::domain::{
    ClassifierStatus, ConfidenceScore, LocalDevicePreference, LocalMlConfig, ModelId,
};
use crate::triage::models::is_model_installed;
use crate::triage::{SemanticScoreError, SemanticScoreFuture, SemanticScorer};

/// Maximum sequence length passed to `ModernBERT` zero-shot NLI inference.
const MAX_SEQUENCE_TOKENS: usize = 512;

/// Concrete compute backend selected by [`probe_device`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveDevice {
    /// Pure-Rust CPU execution backend.
    Cpu,
    /// Apple Metal GPU execution backend.
    Metal,
}

impl ActiveDevice {
    /// Returns the human-readable backend label (`"CPU"` or `"Metal"`).
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Cpu => "CPU",
            Self::Metal => "Metal",
        }
    }
}

/// Error returned when probing a compute backend according to [`LocalDevicePreference`].
#[derive(Debug, Error)]
pub enum ProbeDeviceError {
    /// The caller explicitly requested GPU execution, but no supported GPU backend is available.
    #[error("no GPU backend available ({reason})")]
    NoGpuAvailable {
        /// Human-readable reason explaining why no GPU could be initialized.
        reason: String,
    },
}

/// Error returned when initializing a [`ModernBertNliScorer`].
#[derive(Debug, Error)]
#[error(transparent)]
pub struct InitLocalMlError(#[from] ProbeDeviceError);

/// Probes and selects a `candle` [`Device`] honoring `pref`.
///
/// # Errors
/// Returns [`ProbeDeviceError::NoGpuAvailable`] when `pref` is [`LocalDevicePreference::Gpu`]
/// and no supported GPU accelerator is compiled in or reachable at runtime.
pub fn probe_device(
    pref: LocalDevicePreference,
) -> Result<(Device, ActiveDevice), ProbeDeviceError> {
    match pref {
        LocalDevicePreference::Cpu => Ok((Device::Cpu, ActiveDevice::Cpu)),
        LocalDevicePreference::Auto => {
            #[cfg(feature = "local-ml-metal")]
            if let Ok(device) = Device::new_metal(0) {
                return Ok((device, ActiveDevice::Metal));
            }
            Ok((Device::Cpu, ActiveDevice::Cpu))
        }
        LocalDevicePreference::Gpu => {
            #[cfg(feature = "local-ml-metal")]
            {
                Device::new_metal(0)
                    .map(|device| (device, ActiveDevice::Metal))
                    .map_err(|err| ProbeDeviceError::NoGpuAvailable {
                        reason: format!("Metal initialization failed: {err}"),
                    })
            }
            #[cfg(not(feature = "local-ml-metal"))]
            {
                Err(ProbeDeviceError::NoGpuAvailable {
                    reason: "binary was built without GPU acceleration (enable `local-ml-metal`)"
                        .to_owned(),
                })
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct LabelIndices {
    entailment_idx: usize,
    contradiction_idx: usize,
    num_labels: usize,
}

struct CachedModel {
    model: ModernBertForSequenceClassification,
    tokenizer: Tokenizer,
    label_indices: LabelIndices,
    max_seq_len: usize,
    pad_token_id: u32,
    last_used: Instant,
}

/// Embedded `candle` `ModernBERT` zero-shot NLI scorer supporting lazy load and idle RAM unloading.
///
/// Model weights are loaded safely into memory via [`VarBuilder::from_buffered_safetensors`] on
/// the first scoring request (never during construction) and dropped automatically once idle for
/// at least [`LocalMlConfig::idle_unload`].
#[derive(Clone)]
pub struct ModernBertNliScorer {
    config: LocalMlConfig,
    device: Device,
    active_device: ActiveDevice,
    cached: Arc<Mutex<Option<CachedModel>>>,
}

impl fmt::Debug for ModernBertNliScorer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModernBertNliScorer")
            .field("model", &self.config.model)
            .field("model_dir", &self.config.model_dir)
            .field("active_device", &self.active_device)
            .field("idle_unload", &self.config.idle_unload)
            .field("loaded", &self.is_loaded())
            .finish_non_exhaustive()
    }
}

impl ModernBertNliScorer {
    /// Constructs a new lazy-loading [`ModernBertNliScorer`], probing the target compute device
    /// without loading model weights yet.
    ///
    /// # Errors
    /// Returns [`InitLocalMlError`] if device probing fails (for example, `Gpu` requested with no
    /// available accelerator).
    pub fn new(config: LocalMlConfig) -> Result<Self, InitLocalMlError> {
        let (device, active_device) = probe_device(config.device)?;
        Ok(Self {
            config,
            device,
            active_device,
            cached: Arc::new(Mutex::new(None)),
        })
    }

    /// Returns the probed compute backend used for inference.
    #[must_use]
    pub const fn active_device(&self) -> ActiveDevice {
        self.active_device
    }

    /// Returns `true` if model weights and tokenizer are currently loaded in memory.
    #[must_use]
    pub fn is_loaded(&self) -> bool {
        self.cached.lock().is_ok_and(|guard| guard.is_some())
    }

    /// Drops the cached model if `idle_unload` is configured and the model has been idle for at
    /// least that duration. Returns `true` if weights were actually unloaded.
    #[must_use]
    pub fn unload_if_idle(&self) -> bool {
        let Some(limit) = self.config.idle_unload else {
            return false;
        };
        let Ok(mut guard) = self.cached.lock() else {
            return false;
        };
        let should_unload = guard
            .as_ref()
            .is_some_and(|cached| cached.last_used.elapsed() >= limit);
        if should_unload {
            *guard = None;
            true
        } else {
            false
        }
    }
}

impl SemanticScorer for ModernBertNliScorer {
    fn status(&self) -> ClassifierStatus {
        if !is_model_installed(&self.config.model_dir) {
            return ClassifierStatus::Unavailable {
                reason: format!(
                    "model {} not downloaded yet; run `ferss models pull`",
                    self.config.model
                ),
            };
        }
        match self.active_device {
            ActiveDevice::Metal => ClassifierStatus::LocalGpu {
                backend: self.active_device.label().to_owned(),
                model: self.config.model.as_str().to_owned(),
            },
            ActiveDevice::Cpu => ClassifierStatus::LocalCpu {
                model: self.config.model.as_str().to_owned(),
            },
        }
    }

    fn maybe_unload_idle(&self) {
        // Return value only indicates whether cached weights were actually dropped.
        let _ = self.unload_if_idle();
    }

    fn score_criteria<'a>(
        &'a self,
        text: &'a str,
        criteria: &'a [&'a str],
    ) -> SemanticScoreFuture<'a, Result<Vec<ConfidenceScore>, SemanticScoreError>> {
        if criteria.is_empty() {
            return Box::pin(async { Ok(Vec::new()) });
        }
        let premise = text.to_owned();
        let hypotheses: Vec<String> = criteria
            .iter()
            .map(|criterion| format!("This article is about {criterion}."))
            .collect();
        let cached = Arc::clone(&self.cached);
        let model_dir = self.config.model_dir.clone();
        let model_id = self.config.model.clone();
        let device = self.device.clone();

        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                score_batch_blocking(
                    &cached,
                    &model_dir,
                    &model_id,
                    &device,
                    &premise,
                    &hypotheses,
                )
            })
            .await
            .map_err(|err| SemanticScoreError::Inference {
                reason: format!("local ML worker task failed: {err}"),
            })?
        })
    }
}

fn score_batch_blocking(
    cached_slot: &Arc<Mutex<Option<CachedModel>>>,
    model_dir: &Path,
    model_id: &ModelId,
    device: &Device,
    premise: &str,
    hypotheses: &[String],
) -> Result<Vec<ConfidenceScore>, SemanticScoreError> {
    let (probabilities, label_indices) = {
        let mut guard = cached_slot
            .lock()
            .map_err(|_| SemanticScoreError::Inference {
                reason: "local ML model cache lock was poisoned".to_owned(),
            })?;

        if guard.is_none() {
            *guard = Some(load_cached_model(model_dir, model_id, device)?);
        }
        let Some(cached) = guard.as_mut() else {
            return Err(SemanticScoreError::Inference {
                reason: "local ML model cache was unexpectedly empty after load".to_owned(),
            });
        };
        let label_indices = cached.label_indices;

        let pairs: Vec<(&str, &str)> = hypotheses
            .iter()
            .map(|hypothesis| (premise, hypothesis.as_str()))
            .collect();
        let options = EncodeOptions::default()
            .with_truncation(TruncationParams::new(cached.max_seq_len))
            .with_padding(PaddingParams::batch_longest().with_pad_id(cached.pad_token_id));
        let encodings = cached
            .tokenizer
            .encode(pairs.as_slice(), &options)
            .wait()
            .map_err(|err| SemanticScoreError::Inference {
                reason: format!("tokenization failed: {err}"),
            })?;

        if encodings.len() != hypotheses.len() {
            return Err(SemanticScoreError::LengthMismatch {
                expected: hypotheses.len(),
                actual: encodings.len(),
            });
        }

        let seq_len = encodings.first().map_or(0, tokenizers::Encoding::len);
        if seq_len == 0 {
            return Err(SemanticScoreError::Inference {
                reason: "tokenizer produced empty sequences".to_owned(),
            });
        }
        let batch_size = encodings.len();
        let mut flat_ids = Vec::with_capacity(batch_size.saturating_mul(seq_len));
        let mut flat_mask = Vec::with_capacity(batch_size.saturating_mul(seq_len));
        for encoding in &encodings {
            if encoding.len() != seq_len {
                return Err(SemanticScoreError::Inference {
                    reason: format!(
                        "inconsistent padded sequence length: expected {seq_len}, got {}",
                        encoding.len()
                    ),
                });
            }
            flat_ids.extend_from_slice(encoding.ids());
            match encoding.attention_mask() {
                Some(mask) => flat_mask.extend(mask.iter().map(|&bit| u32::from(bit))),
                None => flat_mask.extend(std::iter::repeat_n(1_u32, seq_len)),
            }
        }

        let input_ids = Tensor::from_vec(flat_ids, (batch_size, seq_len), device)
            .map_err(|err| candle_err(&err))?;
        let attention_mask = Tensor::from_vec(flat_mask, (batch_size, seq_len), device)
            .map_err(|err| candle_err(&err))?;

        // `ModernBertForSequenceClassification::forward` in candle-transformers 0.11.1 already
        // applies softmax over the label dimension, returning class probabilities summing to 1.0.
        let probabilities = cached
            .model
            .forward(&input_ids, &attention_mask)
            .map_err(|err| candle_err(&err))?
            .to_vec2::<f32>()
            .map_err(|err| candle_err(&err))?;
        cached.last_used = Instant::now();
        drop(guard);
        (probabilities, label_indices)
    };

    if probabilities.len() != hypotheses.len() {
        return Err(SemanticScoreError::LengthMismatch {
            expected: hypotheses.len(),
            actual: probabilities.len(),
        });
    }

    probabilities
        .iter()
        .map(|row| entailment_probability(row, label_indices))
        .collect()
}

fn load_cached_model(
    model_dir: &Path,
    model_id: &ModelId,
    device: &Device,
) -> Result<CachedModel, SemanticScoreError> {
    if !is_model_installed(model_dir) {
        return Err(SemanticScoreError::Unavailable {
            reason: format!("model {model_id} not downloaded yet; run `ferss models pull`"),
        });
    }

    let config_path = model_dir.join("config.json");
    let config_bytes =
        std::fs::read(&config_path).map_err(|err| SemanticScoreError::Inference {
            reason: format!("failed to read '{}': {err}", config_path.display()),
        })?;
    let mut config: modernbert::Config =
        serde_json::from_slice(&config_bytes).map_err(|err| SemanticScoreError::Inference {
            reason: format!("invalid ModernBERT config.json: {err}"),
        })?;
    if config.classifier_config.is_none() {
        // Work around `candle-transformers` 0.11.1 typing `label2id` as `HashMap<String, String>`
        // (Hugging Face checkpoints emit integer IDs) and combining `#[serde(default)]` with
        // `#[serde(flatten)]` on `Option<ClassifierConfig>`, which silently yields `None`.
        let classifier_cfg: RawClassifierConfig =
            serde_json::from_slice(&config_bytes).map_err(|err| SemanticScoreError::Inference {
                reason: format!("ModernBERT config.json is missing classifier metadata: {err}"),
            })?;
        config.classifier_config = Some(modernbert::ClassifierConfig {
            id2label: classifier_cfg.id2label,
            label2id: HashMap::new(),
            classifier_pooling: classifier_cfg.classifier_pooling,
        });
    }
    let label_indices = resolve_label_indices(&config)?;
    let max_seq_len = config.max_position_embeddings.min(MAX_SEQUENCE_TOKENS);

    let tokenizer_path = model_dir.join("tokenizer.json");
    let tokenizer =
        tokenizers::from_file(&tokenizer_path).map_err(|err| SemanticScoreError::Inference {
            reason: format!(
                "failed to load tokenizer '{}': {err}",
                tokenizer_path.display()
            ),
        })?;

    let weights_path = model_dir.join("model.safetensors");
    let weights_bytes =
        std::fs::read(&weights_path).map_err(|err| SemanticScoreError::Inference {
            reason: format!("failed to read '{}': {err}", weights_path.display()),
        })?;
    let vb = VarBuilder::from_buffered_safetensors(weights_bytes, DType::F32, device)
        .map_err(|err| candle_err(&err))?;
    let model =
        ModernBertForSequenceClassification::load(vb, &config).map_err(|err| candle_err(&err))?;

    Ok(CachedModel {
        model,
        tokenizer,
        label_indices,
        max_seq_len,
        pad_token_id: config.pad_token_id,
        last_used: Instant::now(),
    })
}

#[derive(Debug, serde::Deserialize)]
struct RawClassifierConfig {
    id2label: HashMap<String, String>,
    #[serde(default)]
    classifier_pooling: modernbert::ClassifierPooling,
}

fn resolve_label_indices(config: &modernbert::Config) -> Result<LabelIndices, SemanticScoreError> {
    let classifier_cfg =
        config
            .classifier_config
            .as_ref()
            .ok_or_else(|| SemanticScoreError::Inference {
                reason: "ModernBERT config.json is missing classifier id2label metadata".to_owned(),
            })?;
    let num_labels = classifier_cfg.id2label.len();
    if num_labels < 2 {
        return Err(SemanticScoreError::Inference {
            reason: format!("expected at least 2 classification labels, found {num_labels}"),
        });
    }

    let mut entailment_idx = None;
    let mut contradiction_idx = None;
    for (raw_id, raw_label) in &classifier_cfg.id2label {
        let Ok(idx) = raw_id.trim().parse::<usize>() else {
            return Err(SemanticScoreError::Inference {
                reason: format!("non-integer id2label key '{raw_id}'"),
            });
        };
        let label = raw_label.trim().to_ascii_lowercase();
        if label == "entailment" {
            entailment_idx = Some(idx);
        } else if matches!(
            label.as_str(),
            "not_entailment" | "contradiction" | "not entailment"
        ) {
            contradiction_idx = Some(idx);
        }
    }

    let (ent_idx, con_idx) = match (entailment_idx, contradiction_idx) {
        (Some(ent), Some(con)) => (ent, con),
        _ if num_labels == 2 => (0, 1),
        _ => {
            return Err(SemanticScoreError::Inference {
                reason: "could not identify entailment and contradiction labels in id2label"
                    .to_owned(),
            });
        }
    };

    if ent_idx >= num_labels || con_idx >= num_labels || ent_idx == con_idx {
        return Err(SemanticScoreError::Inference {
            reason: format!(
                "invalid entailment/contradiction indices ({ent_idx}, {con_idx}) for {num_labels} labels"
            ),
        });
    }

    Ok(LabelIndices {
        entailment_idx: ent_idx,
        contradiction_idx: con_idx,
        num_labels,
    })
}

fn entailment_probability(
    probs: &[f32],
    indices: LabelIndices,
) -> Result<ConfidenceScore, SemanticScoreError> {
    if probs.len() != indices.num_labels {
        return Err(SemanticScoreError::Inference {
            reason: format!(
                "model returned {} label probabilities, expected {}",
                probs.len(),
                indices.num_labels
            ),
        });
    }
    let p_ent = probs[indices.entailment_idx];
    let p_con = probs[indices.contradiction_idx];
    let raw = if indices.num_labels == 2 {
        p_ent
    } else {
        let denom = p_ent + p_con;
        if denom > 0.0 && denom.is_finite() {
            p_ent / denom
        } else {
            return Err(SemanticScoreError::Inference {
                reason: "non-positive or non-finite entailment/contradiction probability mass"
                    .to_owned(),
            });
        }
    };
    if !raw.is_finite() {
        return Err(SemanticScoreError::Inference {
            reason: "model returned non-finite probability".to_owned(),
        });
    }
    ConfidenceScore::new(raw.clamp(0.0, 1.0)).map_err(|err| SemanticScoreError::Inference {
        reason: err.to_string(),
    })
}

fn candle_err(err: &candle_core::Error) -> SemanticScoreError {
    SemanticScoreError::Inference {
        reason: err.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::domain::{
        FeedId, FilterState, RulePattern, TriageAction, TriageMatcher, TriageRule, TriageRuleId,
        UnixMillis,
    };
    use crate::triage::{TriageEngine, TriageInput};

    fn write_synthetic_modernbert(dir: &Path) -> Result<ModelId, Box<dyn std::error::Error>> {
        std::fs::create_dir_all(dir)?;
        let model_id = ModelId::parse("test-org/synth-modernbert")?;

        let vocab_size = 64_usize;
        let hidden_size = 16_usize;
        let intermediate_size = 32_usize;
        let config_json = serde_json::json!({
            "vocab_size": vocab_size,
            "hidden_size": hidden_size,
            "num_hidden_layers": 1,
            "num_attention_heads": 2,
            "intermediate_size": intermediate_size,
            "max_position_embeddings": 64,
            "layer_norm_eps": 1e-5,
            "pad_token_id": 0,
            "global_attn_every_n_layers": 1,
            "global_rope_theta": 160_000.0,
            "local_attention": 16,
            "local_rope_theta": 10_000.0,
            "id2label": {"0": "entailment", "1": "not_entailment"},
            "label2id": {"entailment": 0, "not_entailment": 1},
            "classifier_pooling": "cls"
        });
        std::fs::write(dir.join("config.json"), serde_json::to_vec(&config_json)?)?;
        write_synthetic_tokenizer(&dir.join("tokenizer.json"))?;
        write_synthetic_weights(
            &dir.join("model.safetensors"),
            vocab_size,
            hidden_size,
            intermediate_size,
        )?;
        Ok(model_id)
    }

    fn write_synthetic_tokenizer(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
        let tokenizer_json = serde_json::json!({
            "version": "1.0",
            "truncation": null,
            "padding": null,
            "added_tokens": [
                {"id": 0, "content": "[PAD]", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true},
                {"id": 1, "content": "[UNK]", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true},
                {"id": 2, "content": "[CLS]", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true},
                {"id": 3, "content": "[SEP]", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true}
            ],
            "normalizer": {"type": "Lowercase"},
            "pre_tokenizer": {"type": "Whitespace"},
            "post_processor": {
                "type": "TemplateProcessing",
                "single": [
                    {"SpecialToken": {"id": "[CLS]", "type_id": 0}},
                    {"Sequence": {"id": "A", "type_id": 0}},
                    {"SpecialToken": {"id": "[SEP]", "type_id": 0}}
                ],
                "pair": [
                    {"SpecialToken": {"id": "[CLS]", "type_id": 0}},
                    {"Sequence": {"id": "A", "type_id": 0}},
                    {"SpecialToken": {"id": "[SEP]", "type_id": 0}},
                    {"Sequence": {"id": "B", "type_id": 1}},
                    {"SpecialToken": {"id": "[SEP]", "type_id": 1}}
                ],
                "special_tokens": {
                    "[CLS]": {"id": "[CLS]", "ids": [2], "tokens": ["[CLS]"]},
                    "[SEP]": {"id": "[SEP]", "ids": [3], "tokens": ["[SEP]"]}
                }
            },
            "decoder": null,
            "model": {
                "type": "WordLevel",
                "vocab": {
                    "[PAD]": 0,
                    "[UNK]": 1,
                    "[CLS]": 2,
                    "[SEP]": 3,
                    "this": 4,
                    "article": 5,
                    "is": 6,
                    "about": 7,
                    "rust": 8,
                    "systems": 9,
                    "programming": 10,
                    "crypto": 11
                },
                "unk_token": "[UNK]"
            }
        });
        std::fs::write(path, serde_json::to_vec(&tokenizer_json)?)?;
        Ok(())
    }

    fn write_synthetic_weights(
        path: &Path,
        vocab_size: usize,
        hidden_size: usize,
        intermediate_size: usize,
    ) -> Result<(), candle_core::Error> {
        let dev = Device::Cpu;
        let ones_h = Tensor::ones((hidden_size,), DType::F32, &dev)?;
        let tensors = HashMap::from([
            (
                "model.embeddings.tok_embeddings.weight".to_owned(),
                Tensor::zeros((vocab_size, hidden_size), DType::F32, &dev)?,
            ),
            ("model.embeddings.norm.weight".to_owned(), ones_h.clone()),
            (
                "model.layers.0.attn.Wqkv.weight".to_owned(),
                Tensor::zeros((hidden_size * 3, hidden_size), DType::F32, &dev)?,
            ),
            (
                "model.layers.0.attn.Wo.weight".to_owned(),
                Tensor::zeros((hidden_size, hidden_size), DType::F32, &dev)?,
            ),
            (
                "model.layers.0.mlp.Wi.weight".to_owned(),
                Tensor::zeros((intermediate_size * 2, hidden_size), DType::F32, &dev)?,
            ),
            (
                "model.layers.0.mlp.Wo.weight".to_owned(),
                Tensor::zeros((hidden_size, intermediate_size), DType::F32, &dev)?,
            ),
            ("model.layers.0.mlp_norm.weight".to_owned(), ones_h.clone()),
            ("model.final_norm.weight".to_owned(), ones_h.clone()),
            (
                "head.dense.weight".to_owned(),
                Tensor::zeros((hidden_size, hidden_size), DType::F32, &dev)?,
            ),
            ("head.norm.weight".to_owned(), ones_h),
            (
                "classifier.weight".to_owned(),
                Tensor::zeros((2, hidden_size), DType::F32, &dev)?,
            ),
            // Bias [2.0, 0.0] guarantees high P(entailment) = sigmoid(2.0) ≈ 0.8808.
            (
                "classifier.bias".to_owned(),
                Tensor::from_slice(&[2.0_f32, 0.0_f32], (2,), &dev)?,
            ),
        ]);
        candle_core::safetensors::save(&tensors, path)
    }

    #[test]
    fn probe_device_honors_cpu_and_auto_preferences() -> Result<(), ProbeDeviceError> {
        let (_, cpu_active) = probe_device(LocalDevicePreference::Cpu)?;
        assert_eq!(cpu_active, ActiveDevice::Cpu);
        assert_eq!(cpu_active.label(), "CPU");

        let (_, auto_active) = probe_device(LocalDevicePreference::Auto)?;
        #[cfg(feature = "local-ml-metal")]
        assert!(matches!(
            auto_active,
            ActiveDevice::Metal | ActiveDevice::Cpu
        ));
        #[cfg(not(feature = "local-ml-metal"))]
        assert_eq!(auto_active, ActiveDevice::Cpu);
        Ok(())
    }

    #[tokio::test]
    async fn lazy_loads_scores_batch_unloads_idle_and_reloads()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let model_dir = temp.path().join("synth");
        let model_id = write_synthetic_modernbert(&model_dir)?;

        let scorer = Arc::new(ModernBertNliScorer::new(LocalMlConfig {
            model: model_id.clone(),
            model_dir,
            device: LocalDevicePreference::Cpu,
            idle_unload: Some(Duration::ZERO),
        })?);

        assert!(!scorer.is_loaded());
        assert_eq!(scorer.active_device(), ActiveDevice::Cpu);
        assert_eq!(
            scorer.status(),
            ClassifierStatus::LocalCpu {
                model: model_id.as_str().to_owned(),
            }
        );

        let predictions = scorer
            .score_criteria(
                "Rust systems programming",
                &["systems programming", "crypto"],
            )
            .await?;
        assert!(scorer.is_loaded());
        assert_eq!(predictions.len(), 2);
        for score in &predictions {
            assert!((0.0..=1.0).contains(&score.value()));
            // Zero weights with classifier.bias = [2.0, 0.0] yields softmax([2, 0])[0] ≈ 0.8808.
            assert!((score.value() - 0.8808).abs() < 0.02);
        }

        assert!(scorer.unload_if_idle());
        assert!(!scorer.is_loaded());
        assert!(!scorer.unload_if_idle());

        // End-to-end TriageEngine integration transparently reloads the model.
        let now = UnixMillis::from_millis(1_000);
        let rule = TriageRule {
            id: TriageRuleId::new(),
            feed_id: None,
            name: RulePattern::parse("Systems")?,
            action: TriageAction::Highlight,
            matcher: TriageMatcher::Semantic {
                criterion: RulePattern::parse("systems programming")?,
                threshold: ConfidenceScore::new(0.75)?,
            },
            enabled: true,
            created_at: now,
            updated_at: now,
        };
        let engine =
            TriageEngine::with_semantic_scorer(Arc::clone(&scorer) as Arc<dyn SemanticScorer>);
        let decision = engine
            .classify(
                &[rule],
                &TriageInput {
                    feed_id: FeedId::new(),
                    title: "Rust systems programming",
                    plain_text: "Deep dive",
                    author: None,
                },
            )
            .await;
        assert!(scorer.is_loaded());
        assert_eq!(decision.filter_state, FilterState::Highlighted);
        assert!(decision.relevance_score.is_some_and(|s| s.value() > 0.80));
        assert!(
            decision
                .filter_reason
                .as_deref()
                .is_some_and(|reason| reason.starts_with("Topic: Systems ("))
        );

        engine.maybe_unload_idle();
        assert!(!scorer.is_loaded());
        Ok(())
    }

    #[test]
    fn status_reports_unavailable_when_model_is_missing() -> Result<(), Box<dyn std::error::Error>>
    {
        let model = ModelId::parse("test-org/not-downloaded")?;
        let scorer = ModernBertNliScorer::new(LocalMlConfig {
            model,
            model_dir: Path::new("/nonexistent/ferss-test-model-dir").to_path_buf(),
            device: LocalDevicePreference::Cpu,
            idle_unload: None,
        })?;
        assert!(matches!(
            scorer.status(),
            ClassifierStatus::Unavailable { reason } if reason.contains("ferss models pull")
        ));
        Ok(())
    }

    #[test]
    fn entailment_probability_renormalizes_three_class_nli() -> Result<(), SemanticScoreError> {
        let indices = LabelIndices {
            entailment_idx: 2,
            contradiction_idx: 0,
            num_labels: 3,
        };
        let score = entailment_probability(&[0.2, 0.2, 0.6], indices)?;
        assert!((score.value() - 0.75).abs() < 1e-6);
        Ok(())
    }
}
