//! Feature-gated embedded Tier 1 `candle` zero-shot NLI classifier (`ModernBERT`, `XLM-RoBERTa`, and `DeBERTa-v2`).

use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use candle_core::{DType, Device, Tensor};
use candle_nn::VarBuilder;
use candle_nn::ops::softmax_last_dim;
use candle_transformers::models::debertav2::{self, DebertaV2SeqClassificationModel};
use candle_transformers::models::modernbert::{self, ModernBertForSequenceClassification};
use candle_transformers::models::xlm_roberta::{self, XLMRobertaForSequenceClassification};
use thiserror::Error;
use tokenizers::{EncodeOptions, PaddingParams, Tokenizer, TruncationParams};

use crate::domain::{
    ClassifierStatus, ConfidenceScore, LocalDevicePreference, LocalMlConfig, ModelId,
};
use crate::triage::models::is_model_installed;
use crate::triage::{SemanticScoreError, SemanticScoreFuture, SemanticScorer};

/// Maximum sequence length passed to zero-shot NLI inference.
const MAX_SEQUENCE_TOKENS: usize = 512;

/// Maximum number of `(premise, hypothesis)` pairs evaluated per forward pass to bound activation
/// memory inside small containers (e.g., 4 GB RAM without swap).
const MAX_INFERENCE_BATCH: usize = 4;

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

enum SequenceClassifierModel {
    ModernBert(ModernBertForSequenceClassification),
    XlmRoberta(XLMRobertaForSequenceClassification),
    DebertaV2 {
        model: Box<DebertaV2SeqClassificationModel>,
        uses_token_type_ids: bool,
    },
}

struct CachedModel {
    model: SequenceClassifierModel,
    tokenizer: Tokenizer,
    label_indices: LabelIndices,
    max_seq_len: usize,
    pad_token_id: u32,
    last_used: Instant,
}

/// Embedded `candle` zero-shot NLI scorer supporting `ModernBERT`, `XLM-RoBERTa`, and `DeBERTa-v2`
/// sequence-classification models with lazy load and idle RAM unloading.
///
/// Model weights are memory-mapped via [`VarBuilder::from_mmaped_safetensors`] on the first
/// scoring request (never during construction) so large checkpoints avoid a duplicate heap copy,
/// and dropped automatically once idle for at least [`LocalMlConfig::idle_unload`].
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

        let mut probabilities = Vec::with_capacity(hypotheses.len());
        for chunk in hypotheses.chunks(MAX_INFERENCE_BATCH) {
            probabilities.extend(score_chunk_blocking(cached, device, premise, chunk)?);
        }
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

fn score_chunk_blocking(
    cached: &CachedModel,
    device: &Device,
    premise: &str,
    hypotheses: &[String],
) -> Result<Vec<Vec<f32>>, SemanticScoreError> {
    let needs_type_ids = matches!(
        cached.model,
        SequenceClassifierModel::DebertaV2 {
            uses_token_type_ids: true,
            ..
        }
    );
    let (input_ids, attention_mask, token_type_ids) =
        encode_chunk_tensors(cached, device, premise, hypotheses, needs_type_ids)?;

    match &cached.model {
        SequenceClassifierModel::ModernBert(model) => {
            // `ModernBertForSequenceClassification::forward` in candle-transformers 0.11.1
            // already applies softmax over the label dimension.
            model
                .forward(&input_ids, &attention_mask)
                .map_err(|err| candle_err(&err))?
                .to_vec2::<f32>()
                .map_err(|err| candle_err(&err))
        }
        SequenceClassifierModel::XlmRoberta(model) => {
            let (batch_size, seq_len) = input_ids.dims2().map_err(|err| candle_err(&err))?;
            let zero_type_ids = Tensor::zeros((batch_size, seq_len), DType::U32, device)
                .map_err(|err| candle_err(&err))?;
            let logits = model
                .forward(&input_ids, &attention_mask, &zero_type_ids)
                .map_err(|err| candle_err(&err))?;
            softmax_last_dim(&logits)
                .map_err(|err| candle_err(&err))?
                .to_vec2::<f32>()
                .map_err(|err| candle_err(&err))
        }
        SequenceClassifierModel::DebertaV2 { model, .. } => {
            let logits = model
                .forward(&input_ids, token_type_ids, Some(attention_mask))
                .map_err(|err| candle_err(&err))?;
            softmax_last_dim(&logits)
                .map_err(|err| candle_err(&err))?
                .to_vec2::<f32>()
                .map_err(|err| candle_err(&err))
        }
    }
}

fn encode_chunk_tensors(
    cached: &CachedModel,
    device: &Device,
    premise: &str,
    hypotheses: &[String],
    needs_type_ids: bool,
) -> Result<(Tensor, Tensor, Option<Tensor>), SemanticScoreError> {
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
    let mut flat_type_ids = if needs_type_ids {
        Vec::with_capacity(batch_size.saturating_mul(seq_len))
    } else {
        Vec::new()
    };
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
        if needs_type_ids {
            match encoding.type_ids() {
                Some(types) => flat_type_ids.extend(types.iter().map(|&t| u32::from(t))),
                None => flat_type_ids.extend(std::iter::repeat_n(0_u32, seq_len)),
            }
        }
    }

    let input_ids = Tensor::from_vec(flat_ids, (batch_size, seq_len), device)
        .map_err(|err| candle_err(&err))?;
    let attention_mask = Tensor::from_vec(flat_mask, (batch_size, seq_len), device)
        .map_err(|err| candle_err(&err))?;
    let token_type_ids = if needs_type_ids {
        Some(
            Tensor::from_vec(flat_type_ids, (batch_size, seq_len), device)
                .map_err(|err| candle_err(&err))?,
        )
    } else {
        None
    };
    Ok((input_ids, attention_mask, token_type_ids))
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
    let meta: ModelMeta =
        serde_json::from_slice(&config_bytes).map_err(|err| SemanticScoreError::Inference {
            reason: format!("invalid model config.json: {err}"),
        })?;

    let tokenizer_path = model_dir.join("tokenizer.json");
    let tokenizer =
        tokenizers::from_file(&tokenizer_path).map_err(|err| SemanticScoreError::Inference {
            reason: format!(
                "failed to load tokenizer '{}': {err}",
                tokenizer_path.display()
            ),
        })?;

    let weights_path = model_dir.join("model.safetensors");
    // SAFETY: `ferss models pull` streams weights to `<file>.part` and atomically renames them
    // into place, so installed `model.safetensors` files are never mutated in place. The `VarBuilder`
    // and its memory mapping are dropped when `load_cached_model` returns after weights are copied
    // into `F32` tensors.
    let vb = unsafe { VarBuilder::from_mmaped_safetensors(&[&weights_path], DType::F32, device) }
        .map_err(|err| candle_err(&err))?;

    let parts = match meta.model_type.as_deref() {
        Some("xlm-roberta") => load_xlm_roberta_model(&config_bytes, meta.id2label.as_ref(), vb)?,
        Some("deberta-v2") => load_deberta_v2_model(&config_bytes, meta.id2label.as_ref(), &vb)?,
        Some("modernbert") | None => load_modernbert_model(&config_bytes, meta, vb)?,
        Some(other) => {
            return Err(SemanticScoreError::Inference {
                reason: format!(
                    "unsupported local ML model_type '{other}' (expected 'modernbert', 'xlm-roberta', or 'deberta-v2')"
                ),
            });
        }
    };

    Ok(CachedModel {
        model: parts.model,
        tokenizer,
        label_indices: parts.labels,
        max_seq_len: parts.max_seq_len,
        pad_token_id: parts.pad_token_id,
        last_used: Instant::now(),
    })
}

struct LoadedModelParts {
    model: SequenceClassifierModel,
    labels: LabelIndices,
    max_seq_len: usize,
    pad_token_id: u32,
}

fn load_deberta_v2_model(
    config_bytes: &[u8],
    id2label: Option<&HashMap<String, String>>,
    vb: &VarBuilder<'_>,
) -> Result<LoadedModelParts, SemanticScoreError> {
    let cfg: debertav2::Config =
        serde_json::from_slice(config_bytes).map_err(|err| SemanticScoreError::Inference {
            reason: format!("invalid DeBERTa-v2 config.json: {err}"),
        })?;
    let id2label = id2label.ok_or_else(|| SemanticScoreError::Inference {
        reason: "DeBERTa-v2 config.json is missing classifier id2label metadata".to_owned(),
    })?;
    let label_indices = resolve_label_indices(id2label)?;
    let id2label_override = if cfg.id2label.is_none() {
        let mut parsed = HashMap::with_capacity(id2label.len());
        for (raw_id, label) in id2label {
            let idx = raw_id
                .trim()
                .parse::<u32>()
                .map_err(|_| SemanticScoreError::Inference {
                    reason: format!("non-integer id2label key '{raw_id}'"),
                })?;
            parsed.insert(idx, label.clone());
        }
        Some(parsed)
    } else {
        None
    };
    let loaded = DebertaV2SeqClassificationModel::load(vb.pp("deberta"), &cfg, id2label_override)
        .map_err(|err| candle_err(&err))?;
    let pad_token_id = u32::try_from(cfg.pad_token_id.unwrap_or(0)).unwrap_or(0);
    let max_seq_len = cfg.max_position_embeddings.min(MAX_SEQUENCE_TOKENS);
    Ok(LoadedModelParts {
        model: SequenceClassifierModel::DebertaV2 {
            model: Box::new(loaded),
            uses_token_type_ids: cfg.type_vocab_size > 0,
        },
        labels: label_indices,
        max_seq_len,
        pad_token_id,
    })
}

fn load_xlm_roberta_model(
    config_bytes: &[u8],
    id2label: Option<&HashMap<String, String>>,
    vb: VarBuilder<'_>,
) -> Result<LoadedModelParts, SemanticScoreError> {
    let cfg: xlm_roberta::Config =
        serde_json::from_slice(config_bytes).map_err(|err| SemanticScoreError::Inference {
            reason: format!("invalid XLM-RoBERTa config.json: {err}"),
        })?;
    let id2label = id2label.ok_or_else(|| SemanticScoreError::Inference {
        reason: "XLM-RoBERTa config.json is missing classifier id2label metadata".to_owned(),
    })?;
    let label_indices = resolve_label_indices(id2label)?;
    let pad_offset = usize::try_from(cfg.pad_token_id)
        .unwrap_or(1)
        .saturating_add(1);
    let max_seq_len = cfg
        .max_position_embeddings
        .saturating_sub(pad_offset)
        .min(MAX_SEQUENCE_TOKENS);
    let loaded = XLMRobertaForSequenceClassification::new(label_indices.num_labels, &cfg, vb)
        .map_err(|err| candle_err(&err))?;
    Ok(LoadedModelParts {
        model: SequenceClassifierModel::XlmRoberta(loaded),
        labels: label_indices,
        max_seq_len,
        pad_token_id: cfg.pad_token_id,
    })
}

fn load_modernbert_model(
    config_bytes: &[u8],
    meta: ModelMeta,
    vb: VarBuilder<'_>,
) -> Result<LoadedModelParts, SemanticScoreError> {
    let mut cfg: modernbert::Config =
        serde_json::from_slice(config_bytes).map_err(|err| SemanticScoreError::Inference {
            reason: format!("invalid ModernBERT config.json: {err}"),
        })?;
    if cfg.classifier_config.is_none() {
        // Work around `candle-transformers` 0.11.1 typing `label2id` as `HashMap<String, String>`
        // (Hugging Face checkpoints emit integer IDs) and combining `#[serde(default)]` with
        // `#[serde(flatten)]` on `Option<ClassifierConfig>`, which silently yields `None`.
        let id2label = meta.id2label.ok_or_else(|| SemanticScoreError::Inference {
            reason: "ModernBERT config.json is missing classifier id2label metadata".to_owned(),
        })?;
        cfg.classifier_config = Some(modernbert::ClassifierConfig {
            id2label,
            label2id: HashMap::new(),
            classifier_pooling: meta.classifier_pooling,
        });
    }
    let id2label = &cfg
        .classifier_config
        .as_ref()
        .ok_or_else(|| SemanticScoreError::Inference {
            reason: "ModernBERT config.json is missing classifier id2label metadata".to_owned(),
        })?
        .id2label;
    let label_indices = resolve_label_indices(id2label)?;
    let max_seq_len = cfg.max_position_embeddings.min(MAX_SEQUENCE_TOKENS);
    let loaded =
        ModernBertForSequenceClassification::load(vb, &cfg).map_err(|err| candle_err(&err))?;
    Ok(LoadedModelParts {
        model: SequenceClassifierModel::ModernBert(loaded),
        labels: label_indices,
        max_seq_len,
        pad_token_id: cfg.pad_token_id,
    })
}

#[derive(Debug, serde::Deserialize)]
struct ModelMeta {
    #[serde(default)]
    model_type: Option<String>,
    #[serde(default)]
    id2label: Option<HashMap<String, String>>,
    #[serde(default)]
    classifier_pooling: modernbert::ClassifierPooling,
}

fn resolve_label_indices(
    id2label: &HashMap<String, String>,
) -> Result<LabelIndices, SemanticScoreError> {
    let num_labels = id2label.len();
    if num_labels < 2 {
        return Err(SemanticScoreError::Inference {
            reason: format!("expected at least 2 classification labels, found {num_labels}"),
        });
    }

    let mut entailment_idx = None;
    let mut contradiction_idx = None;
    for (raw_id, raw_label) in id2label {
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

    fn write_synthetic_xlm_roberta(dir: &Path) -> Result<ModelId, Box<dyn std::error::Error>> {
        std::fs::create_dir_all(dir)?;
        let model_id = ModelId::parse("test-org/synth-xlm-roberta")?;

        let vocab_size = 64_usize;
        let hidden_size = 16_usize;
        let intermediate_size = 32_usize;
        let max_position_embeddings = 64_usize;
        let type_vocab_size = 1_usize;
        let config_json = serde_json::json!({
            "model_type": "xlm-roberta",
            "vocab_size": vocab_size,
            "hidden_size": hidden_size,
            "num_hidden_layers": 1,
            "num_attention_heads": 2,
            "intermediate_size": intermediate_size,
            "hidden_act": "gelu",
            "hidden_dropout_prob": 0.1,
            "attention_probs_dropout_prob": 0.1,
            "max_position_embeddings": max_position_embeddings,
            "type_vocab_size": type_vocab_size,
            "position_embedding_type": "absolute",
            "layer_norm_eps": 1e-5,
            "pad_token_id": 1,
            "id2label": {"0": "entailment", "1": "not_entailment"}
        });
        std::fs::write(dir.join("config.json"), serde_json::to_vec(&config_json)?)?;
        write_synthetic_tokenizer(&dir.join("tokenizer.json"))?;
        write_synthetic_xlm_roberta_weights(
            &dir.join("model.safetensors"),
            vocab_size,
            hidden_size,
            intermediate_size,
            max_position_embeddings,
            type_vocab_size,
        )?;
        Ok(model_id)
    }

    fn write_synthetic_xlm_roberta_weights(
        path: &Path,
        vocab_size: usize,
        hidden_size: usize,
        intermediate_size: usize,
        max_position_embeddings: usize,
        type_vocab_size: usize,
    ) -> Result<(), candle_core::Error> {
        let dev = Device::Cpu;
        let ones_h = Tensor::ones((hidden_size,), DType::F32, &dev)?;
        let zeros_h = Tensor::zeros((hidden_size,), DType::F32, &dev)?;
        let zeros_i = Tensor::zeros((intermediate_size,), DType::F32, &dev)?;
        let p = "roberta.encoder.layer.0";
        let tensors = HashMap::from([
            (
                "roberta.embeddings.word_embeddings.weight".to_owned(),
                Tensor::zeros((vocab_size, hidden_size), DType::F32, &dev)?,
            ),
            (
                "roberta.embeddings.position_embeddings.weight".to_owned(),
                Tensor::zeros((max_position_embeddings, hidden_size), DType::F32, &dev)?,
            ),
            (
                "roberta.embeddings.token_type_embeddings.weight".to_owned(),
                Tensor::zeros((type_vocab_size, hidden_size), DType::F32, &dev)?,
            ),
            (
                "roberta.embeddings.LayerNorm.weight".to_owned(),
                ones_h.clone(),
            ),
            (
                "roberta.embeddings.LayerNorm.bias".to_owned(),
                zeros_h.clone(),
            ),
            (
                format!("{p}.attention.self.query.weight"),
                Tensor::zeros((hidden_size, hidden_size), DType::F32, &dev)?,
            ),
            (format!("{p}.attention.self.query.bias"), zeros_h.clone()),
            (
                format!("{p}.attention.self.key.weight"),
                Tensor::zeros((hidden_size, hidden_size), DType::F32, &dev)?,
            ),
            (format!("{p}.attention.self.key.bias"), zeros_h.clone()),
            (
                format!("{p}.attention.self.value.weight"),
                Tensor::zeros((hidden_size, hidden_size), DType::F32, &dev)?,
            ),
            (format!("{p}.attention.self.value.bias"), zeros_h.clone()),
            (
                format!("{p}.attention.output.dense.weight"),
                Tensor::zeros((hidden_size, hidden_size), DType::F32, &dev)?,
            ),
            (format!("{p}.attention.output.dense.bias"), zeros_h.clone()),
            (
                format!("{p}.attention.output.LayerNorm.weight"),
                ones_h.clone(),
            ),
            (
                format!("{p}.attention.output.LayerNorm.bias"),
                zeros_h.clone(),
            ),
            (
                format!("{p}.intermediate.dense.weight"),
                Tensor::zeros((intermediate_size, hidden_size), DType::F32, &dev)?,
            ),
            (format!("{p}.intermediate.dense.bias"), zeros_i),
            (
                format!("{p}.output.dense.weight"),
                Tensor::zeros((hidden_size, intermediate_size), DType::F32, &dev)?,
            ),
            (format!("{p}.output.dense.bias"), zeros_h.clone()),
            (format!("{p}.output.LayerNorm.weight"), ones_h),
            (format!("{p}.output.LayerNorm.bias"), zeros_h.clone()),
            (
                "classifier.dense.weight".to_owned(),
                Tensor::zeros((hidden_size, hidden_size), DType::F32, &dev)?,
            ),
            ("classifier.dense.bias".to_owned(), zeros_h),
            (
                "classifier.out_proj.weight".to_owned(),
                Tensor::zeros((2, hidden_size), DType::F32, &dev)?,
            ),
            // Bias [2.0, 0.0] yields softmax([2, 0])[0] ≈ 0.8808.
            (
                "classifier.out_proj.bias".to_owned(),
                Tensor::from_slice(&[2.0_f32, 0.0_f32], (2,), &dev)?,
            ),
        ]);
        candle_core::safetensors::save(&tensors, path)
    }

    #[tokio::test]
    async fn xlm_roberta_loads_and_scores_batch() -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let model_dir = temp.path().join("synth-xlmr");
        let model_id = write_synthetic_xlm_roberta(&model_dir)?;

        let scorer = ModernBertNliScorer::new(LocalMlConfig {
            model: model_id,
            model_dir,
            device: LocalDevicePreference::Cpu,
            idle_unload: None,
        })?;
        let predictions = scorer
            .score_criteria(
                "40C3 Nachrichten aus Hamburg",
                &["Chaos Communication Congress", "sports"],
            )
            .await?;
        assert!(scorer.is_loaded());
        assert_eq!(predictions.len(), 2);
        for score in predictions {
            assert!((score.value() - 0.8808).abs() < 0.02);
        }
        Ok(())
    }

    #[tokio::test]
    async fn scores_more_than_max_inference_batch_clauses_in_chunks()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let model_dir = temp.path().join("synth-chunked");
        let model_id = write_synthetic_modernbert(&model_dir)?;

        let scorer = ModernBertNliScorer::new(LocalMlConfig {
            model: model_id,
            model_dir,
            device: LocalDevicePreference::Cpu,
            idle_unload: None,
        })?;
        let clauses = [
            "rust",
            "systems",
            "programming",
            "security",
            "tooling",
            "linux",
            "compilers",
            "databases",
            "crypto",
        ];
        assert!(clauses.len() > MAX_INFERENCE_BATCH);
        let predictions = scorer
            .score_criteria("Rust systems programming", &clauses)
            .await?;
        assert_eq!(predictions.len(), clauses.len());
        for score in predictions {
            assert!((score.value() - 0.8808).abs() < 0.02);
        }
        Ok(())
    }

    fn write_synthetic_deberta_v2(dir: &Path) -> Result<ModelId, Box<dyn std::error::Error>> {
        std::fs::create_dir_all(dir)?;
        let model_id = ModelId::parse("test-org/synth-deberta-v2")?;
        let vocab_size = 64_usize;
        let hidden_size = 16_usize;
        let intermediate_size = 32_usize;
        let max_position_embeddings = 64_usize;
        let config_json = serde_json::json!({
            "model_type": "deberta-v2",
            "vocab_size": vocab_size,
            "hidden_size": hidden_size,
            "num_hidden_layers": 1,
            "num_attention_heads": 2,
            "intermediate_size": intermediate_size,
            "hidden_act": "gelu",
            "hidden_dropout_prob": 0.0,
            "attention_probs_dropout_prob": 0.0,
            "max_position_embeddings": max_position_embeddings,
            "type_vocab_size": 0,
            "initializer_range": 0.02,
            "layer_norm_eps": 1e-7,
            "relative_attention": true,
            "max_relative_positions": -1,
            "pad_token_id": 0,
            "position_biased_input": false,
            "pos_att_type": ["p2c", "c2p"],
            "position_buckets": 16,
            "share_att_key": true,
            "norm_rel_ebd": "layer_norm",
            "pooler_hidden_size": hidden_size,
            "pooler_dropout": 0.0,
            "pooler_hidden_act": "gelu",
            "id2label": {"0": "entailment", "1": "neutral", "2": "contradiction"}
        });
        std::fs::write(dir.join("config.json"), serde_json::to_vec(&config_json)?)?;
        write_synthetic_tokenizer(&dir.join("tokenizer.json"))?;
        write_synthetic_deberta_v2_weights(
            &dir.join("model.safetensors"),
            vocab_size,
            hidden_size,
            intermediate_size,
        )?;
        Ok(model_id)
    }

    fn write_synthetic_deberta_v2_weights(
        path: &Path,
        vocab_size: usize,
        hidden_size: usize,
        intermediate_size: usize,
    ) -> Result<(), candle_core::Error> {
        let dev = Device::Cpu;
        let ones_h = Tensor::ones((hidden_size,), DType::F32, &dev)?;
        let zeros_h = Tensor::zeros((hidden_size,), DType::F32, &dev)?;
        let zeros_i = Tensor::zeros((intermediate_size,), DType::F32, &dev)?;
        let p = "deberta.encoder.layer.0";
        let tensors = HashMap::from([
            (
                "deberta.embeddings.word_embeddings.weight".to_owned(),
                Tensor::zeros((vocab_size, hidden_size), DType::F32, &dev)?,
            ),
            (
                "deberta.embeddings.LayerNorm.weight".to_owned(),
                ones_h.clone(),
            ),
            (
                "deberta.embeddings.LayerNorm.bias".to_owned(),
                zeros_h.clone(),
            ),
            (
                "deberta.encoder.rel_embeddings.weight".to_owned(),
                Tensor::zeros((32, hidden_size), DType::F32, &dev)?,
            ),
            (
                "deberta.encoder.LayerNorm.weight".to_owned(),
                ones_h.clone(),
            ),
            ("deberta.encoder.LayerNorm.bias".to_owned(), zeros_h.clone()),
            (
                format!("{p}.attention.self.query_proj.weight"),
                Tensor::zeros((hidden_size, hidden_size), DType::F32, &dev)?,
            ),
            (
                format!("{p}.attention.self.query_proj.bias"),
                zeros_h.clone(),
            ),
            (
                format!("{p}.attention.self.key_proj.weight"),
                Tensor::zeros((hidden_size, hidden_size), DType::F32, &dev)?,
            ),
            (format!("{p}.attention.self.key_proj.bias"), zeros_h.clone()),
            (
                format!("{p}.attention.self.value_proj.weight"),
                Tensor::zeros((hidden_size, hidden_size), DType::F32, &dev)?,
            ),
            (
                format!("{p}.attention.self.value_proj.bias"),
                zeros_h.clone(),
            ),
            (
                format!("{p}.attention.output.dense.weight"),
                Tensor::zeros((hidden_size, hidden_size), DType::F32, &dev)?,
            ),
            (format!("{p}.attention.output.dense.bias"), zeros_h.clone()),
            (
                format!("{p}.attention.output.LayerNorm.weight"),
                ones_h.clone(),
            ),
            (
                format!("{p}.attention.output.LayerNorm.bias"),
                zeros_h.clone(),
            ),
            (
                format!("{p}.intermediate.dense.weight"),
                Tensor::zeros((intermediate_size, hidden_size), DType::F32, &dev)?,
            ),
            (format!("{p}.intermediate.dense.bias"), zeros_i),
            (
                format!("{p}.output.dense.weight"),
                Tensor::zeros((hidden_size, intermediate_size), DType::F32, &dev)?,
            ),
            (format!("{p}.output.dense.bias"), zeros_h.clone()),
            (format!("{p}.output.LayerNorm.weight"), ones_h),
            (format!("{p}.output.LayerNorm.bias"), zeros_h.clone()),
            (
                "pooler.dense.weight".to_owned(),
                Tensor::zeros((hidden_size, hidden_size), DType::F32, &dev)?,
            ),
            ("pooler.dense.bias".to_owned(), zeros_h),
            (
                "classifier.weight".to_owned(),
                Tensor::zeros((3, hidden_size), DType::F32, &dev)?,
            ),
            // Bias [2.0, 5.0, 0.0] -> normalized P(ent)/(P(ent)+P(con)) = exp(2)/(exp(2)+exp(0)) ≈ 0.8808.
            (
                "classifier.bias".to_owned(),
                Tensor::from_slice(&[2.0_f32, 5.0_f32, 0.0_f32], (3,), &dev)?,
            ),
        ]);
        candle_core::safetensors::save(&tensors, path)
    }

    #[tokio::test]
    async fn deberta_v2_loads_and_scores_three_class_nli_batch()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let model_dir = temp.path().join("synth-deberta");
        let model_id = write_synthetic_deberta_v2(&model_dir)?;

        let scorer = ModernBertNliScorer::new(LocalMlConfig {
            model: model_id,
            model_dir,
            device: LocalDevicePreference::Cpu,
            idle_unload: None,
        })?;
        let predictions = scorer
            .score_criteria(
                "40C3 Nachrichten aus Hamburg",
                &["Chaos Communication Congress", "sports"],
            )
            .await?;
        assert!(scorer.is_loaded());
        assert_eq!(predictions.len(), 2);
        for score in predictions {
            assert!((score.value() - 0.8808).abs() < 0.02);
        }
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
