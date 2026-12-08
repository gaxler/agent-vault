use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, ensure};
use candle_core::{DType, Device, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::bert::{BertModel, Config};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use tokenizers::{PaddingParams, Tokenizer, TruncationParams};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

use crate::vault::Vault;

const REPOSITORY: &str = "BAAI/bge-small-en-v1.5";
const REVISION: &str = "5c38ec7c405ec4b44b94cc5a9bb96e735b38267a";
const MAX_TOKENS: usize = 512;
const QUERY_PREFIX: &str = "Represent this sentence for searching relevant passages: ";

pub const DIMENSIONS: usize = 384;
// Bump the suffix when the document input format changes.
pub fn model_id() -> String {
    format!("{REPOSITORY}@{REVISION}:cls-{MAX_TOKENS}-v1")
}

pub struct Model {
    model: BertModel,
    tokenizer: Tokenizer,
}

impl Model {
    pub fn load(vault: &Vault) -> Result<Self> {
        let cache = vault.model_cache(REVISION)?;
        let client = ureq::Agent::config_builder()
            .https_only(true)
            .timeout_global(Some(Duration::from_secs(300)))
            .tls_config(
                TlsConfig::builder()
                    .provider(TlsProvider::NativeTls)
                    .root_certs(RootCerts::PlatformVerifier)
                    .build(),
            )
            .build()
            .new_agent();
        let config_bytes = model_file(
            &client,
            &cache,
            "config.json",
            743,
            "094f8e891b932f2000c92cfc663bac4c62069f5d8af5b5278c4306aef3084750",
        )?;
        let config: Config =
            serde_json::from_slice(&config_bytes).context("reading BGE model configuration")?;
        let tokenizer_bytes = model_file(
            &client,
            &cache,
            "tokenizer.json",
            711_396,
            "d241a60d5e8f04cc1b2b3e9ef7a4921b27bf526d9f6050ab90f9267a1f9e5c66",
        )?;
        let mut tokenizer = Tokenizer::from_bytes(&tokenizer_bytes)
            .map_err(|err| anyhow!("loading BGE tokenizer: {err}"))?;
        tokenizer.with_padding(Some(PaddingParams::default()));
        tokenizer
            .with_truncation(Some(TruncationParams {
                max_length: MAX_TOKENS,
                ..TruncationParams::default()
            }))
            .map_err(|err| anyhow!("configuring BGE tokenizer: {err}"))?;

        let weights = model_file(
            &client,
            &cache,
            "model.safetensors",
            133_466_304,
            "3c9f31665447c8911517620762200d2245a2518d6e7208acc78cd9db317e21ad",
        )?;
        let weights = VarBuilder::from_buffered_safetensors(weights, DType::F32, &Device::Cpu)
            .context("reading BGE model weights")?;
        let model = BertModel::load(weights, &config).context("loading BGE model")?;
        Ok(Self { model, tokenizer })
    }

    pub fn embed(&self, inputs: &[String]) -> Result<Vec<Vec<f32>>> {
        let tokens = self
            .tokenizer
            .encode_batch(inputs.iter().map(String::as_str).collect(), true)
            .map_err(|err| anyhow!("tokenizing embedding input: {err}"))?;
        let Some(first) = tokens.first() else {
            return Ok(Vec::new());
        };
        let shape = (tokens.len(), first.len());
        let device = &self.model.device;
        let ids = tokens
            .iter()
            .flat_map(|token| token.get_ids().iter().copied())
            .collect();
        let types = tokens
            .iter()
            .flat_map(|token| token.get_type_ids().iter().copied())
            .collect();
        let mask = tokens
            .iter()
            .flat_map(|token| token.get_attention_mask().iter().copied())
            .collect();
        let ids = Tensor::from_vec(ids, shape, device)?;
        let types = Tensor::from_vec(types, shape, device)?;
        let mask = Tensor::from_vec(mask, shape, device)?;
        let hidden = self
            .model
            .forward(&ids, &types, Some(&mask))
            .context("running BGE inference")?;
        // BGE uses the first token's hidden state, followed by L2 normalization.
        let mut vectors = hidden.narrow(1, 0, 1)?.squeeze(1)?.to_vec2::<f32>()?;
        for vector in &mut vectors {
            let norm = vector.iter().map(|value| value * value).sum::<f32>().sqrt();
            ensure!(
                vector.len() == DIMENSIONS && norm.is_finite() && norm > 0.0,
                "invalid BGE embedding"
            );
            for value in vector {
                *value /= norm;
            }
        }
        Ok(vectors)
    }

    pub fn embed_query(&self, query: &str) -> Result<Vec<f32>> {
        self.embed(&[format!("{QUERY_PREFIX}{query}")])?
            .pop()
            .context("model returned no query embedding")
    }
}

fn model_file(
    client: &ureq::Agent,
    cache: &Path,
    file: &str,
    size: usize,
    sha256: &str,
) -> Result<Vec<u8>> {
    let path = cache.join(file);
    let matches =
        |bytes: &[u8]| bytes.len() == size && format!("{:x}", Sha256::digest(bytes)) == sha256;
    match fs::read(&path) {
        Ok(bytes) if matches(&bytes) => return Ok(bytes),
        Ok(_) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
    }

    fs::create_dir_all(cache)
        .with_context(|| format!("creating model cache {}", cache.display()))?;
    let url = format!("https://huggingface.co/{REPOSITORY}/resolve/{REVISION}/{file}");
    let mut response = client
        .get(&url)
        .call()
        .with_context(|| format!("downloading {file} for {REPOSITORY}"))?;
    let mut bytes = Vec::with_capacity(size);
    response
        .body_mut()
        .as_reader()
        .take(size as u64 + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("downloading {file} for {REPOSITORY}"))?;
    ensure!(
        matches(&bytes),
        "downloaded model file {file} failed its integrity check"
    );
    let mut temp = NamedTempFile::new_in(cache)?;
    temp.write_all(&bytes)?;
    temp.persist(&path)
        .with_context(|| format!("caching {}", path.display()))?;
    Ok(bytes)
}
