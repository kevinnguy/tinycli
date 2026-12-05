//! Model resolution, download, verification, caching, and generation.
//!
//! Models are GGUF files, swappable, capped at 2 GB. The shared default
//! is Qwen3-0.6B-Q8_0 — Locommit's model. The only network use in the
//! whole program is here, in the explicit first-run download; generation
//! itself never touches the network.

use crate::task::GenParams;
use anyhow::{Context, Result};
use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::params::LlamaModelParams;
use llama_cpp_2::model::{LlamaChatMessage, LlamaModel};
use llama_cpp_2::sampling::LlamaSampler;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

/// Hard cap: no model larger than 2 GiB. The cap is about RAM at
/// inference, not distribution size.
pub const MAX_MODEL_BYTES: u64 = 2 * 1024 * 1024 * 1024;

pub const DEFAULT_MODEL_REPO: &str = "Qwen/Qwen3-0.6B-GGUF";
pub const DEFAULT_MODEL_FILE: &str = "Qwen3-0.6B-Q8_0.gguf";

/// Hugging Face id for the default model, in `owner/repo/file.gguf` form.
pub const DEFAULT_MODEL_SPEC: &str = "Qwen/Qwen3-0.6B-GGUF/Qwen3-0.6B-Q8_0.gguf";

// ---------------------------------------------------------------------------
// Paths
// ---------------------------------------------------------------------------

pub fn cache_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(|| PathBuf::from(".cache"))
        .join("tinycli")
}

pub fn models_dir() -> PathBuf {
    cache_dir().join("models")
}

pub fn config_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join("tinycli")
        .join("config.toml")
}

// ---------------------------------------------------------------------------
// Config: the active model, and nothing else.
// ---------------------------------------------------------------------------

pub fn active_model_path() -> Result<Option<PathBuf>> {
    let path = config_path();
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(None);
    };
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("active_model") {
            if let Some(eq) = rest.find('=') {
                let value = rest[eq + 1..].trim().trim_matches('"').trim();
                if !value.is_empty() {
                    return Ok(Some(PathBuf::from(value)));
                }
            }
        }
    }
    Ok(None)
}

fn set_active_model(path: &Path) -> Result<()> {
    let config = config_path();
    if let Some(parent) = config.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&config, format!("active_model = \"{}\"\n", path.display()))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Cached models
// ---------------------------------------------------------------------------

pub struct CachedModel {
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
}

pub fn list_models() -> Result<Vec<CachedModel>> {
    let dir = models_dir();
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "gguf") {
                if let Ok(meta) = entry.metadata() {
                    out.push(CachedModel {
                        name: entry.file_name().to_string_lossy().into_owned(),
                        path,
                        size: meta.len(),
                    });
                }
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

fn check_size(path: &Path) -> Result<u64> {
    let size = std::fs::metadata(path)
        .with_context(|| format!("cannot stat {}", path.display()))?
        .len();
    if size > MAX_MODEL_BYTES {
        anyhow::bail!(
            "model {} is {} MB, over the 2 GB cap",
            path.display(),
            size / (1024 * 1024)
        );
    }
    Ok(size)
}

// ---------------------------------------------------------------------------
// Resolution: path, Hugging Face id, Ollama name, alias.
// ---------------------------------------------------------------------------

enum Resolved {
    /// A local file that already exists.
    Local(PathBuf),
    /// Needs downloading from Hugging Face.
    Remote { repo: String, file: String },
}

/// Resolve a user-supplied model spec without downloading anything.
fn resolve_spec(spec: &str) -> Result<Resolved> {
    let spec = spec.trim();
    if spec.is_empty() {
        anyhow::bail!("empty model spec");
    }
    // Alias for the default.
    if matches!(
        spec,
        "default" | "Qwen3-0.6B" | "qwen3-0.6b" | "Qwen3-0.6B-Q8_0"
    ) {
        return Ok(Resolved::Remote {
            repo: DEFAULT_MODEL_REPO.to_string(),
            file: DEFAULT_MODEL_FILE.to_string(),
        });
    }
    // A local file.
    if spec.ends_with(".gguf") {
        let path = PathBuf::from(spec);
        if path.exists() {
            check_size(&path)?;
            return Ok(Resolved::Local(path));
        }
        // Not a local file: maybe a cached one, by file name.
        let cached = models_dir().join(spec);
        if cached.exists() {
            check_size(&cached)?;
            return Ok(Resolved::Local(cached));
        }
        // Otherwise a Hugging Face id: owner/repo/file.gguf.
        let mut parts = spec.rsplitn(2, '/');
        let file = parts.next().unwrap_or("");
        let repo = parts.next().unwrap_or("");
        if !repo.is_empty() && file.ends_with(".gguf") && repo.contains('/') {
            return Ok(Resolved::Remote {
                repo: repo.to_string(),
                file: file.to_string(),
            });
        }
        anyhow::bail!("no such model file: {spec}");
    }
    // An Ollama model name (contains ':' or is a bare name).
    if let Some(path) = ollama_lookup(spec)? {
        return Ok(Resolved::Local(path));
    }
    anyhow::bail!(
        "cannot resolve model {spec:?}: expected a local .gguf path, a Hugging Face id (owner/repo/file.gguf), or an Ollama model name"
    );
}

/// Look up an Ollama model in its local store (no server needed).
/// Manifests live at $OLLAMA_MODELS/manifests/registry.ollama.ai/library/
/// <name>/<tag>; the model blob is addressed by sha256 in blobs/.
fn ollama_lookup(name: &str) -> Result<Option<PathBuf>> {
    let base = std::env::var("OLLAMA_MODELS")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            dirs::home_dir()
                .unwrap_or_default()
                .join(".ollama")
                .join("models")
        });
    let (name, tag) = match name.split_once(':') {
        Some((n, t)) => (n, t),
        None => (name, "latest"),
    };
    let manifest = base
        .join("manifests")
        .join("registry.ollama.ai")
        .join("library")
        .join(name)
        .join(tag);
    let Ok(text) = std::fs::read_to_string(&manifest) else {
        return Ok(None);
    };
    let value: serde_json::Value = serde_json::from_str(&text)?;
    let layers = value
        .get("layers")
        .and_then(|l| l.as_array())
        .cloned()
        .unwrap_or_default();
    for layer in layers {
        let media = layer
            .get("mediaType")
            .and_then(|m| m.as_str())
            .unwrap_or("");
        let digest = layer.get("digest").and_then(|d| d.as_str()).unwrap_or("");
        if media == "application/vnd.ollama.image.model" {
            if let Some(hex) = digest.strip_prefix("sha256:") {
                let blob = base.join("blobs").join(format!("sha256-{hex}"));
                if blob.exists() {
                    check_size(&blob)?;
                    return Ok(Some(blob));
                }
            }
        }
    }
    Ok(None)
}

// ---------------------------------------------------------------------------
// Download from Hugging Face, with progress bar and verification.
// ---------------------------------------------------------------------------

/// File metadata from the Hugging Face API: LFS size and sha256 (oid).
/// Best effort — if the API is unreachable, downloading proceeds with a
/// warning and only the size is checked afterwards.
struct HfMeta {
    size: Option<u64>,
    sha256: Option<String>,
}

fn hf_meta(repo: &str, file: &str) -> HfMeta {
    let url = format!("https://huggingface.co/api/models/{repo}/tree/main/{file}");
    let Ok(resp) = reqwest::blocking::Client::new().get(&url).send() else {
        return HfMeta {
            size: None,
            sha256: None,
        };
    };
    let Ok(value) = resp.json::<serde_json::Value>() else {
        return HfMeta {
            size: None,
            sha256: None,
        };
    };
    let lfs = value.get("lfs");
    HfMeta {
        size: lfs.and_then(|l| l.get("size")).and_then(|s| s.as_u64()),
        sha256: lfs
            .and_then(|l| l.get("oid"))
            .and_then(|o| o.as_str())
            .map(|s| s.to_string()),
    }
}

fn download_hf(repo: &str, file: &str) -> Result<PathBuf> {
    let meta = hf_meta(repo, file);
    if let Some(size) = meta.size {
        if size > MAX_MODEL_BYTES {
            anyhow::bail!(
                "model {repo}/{file} is {} MB, over the 2 GB cap",
                size / (1024 * 1024)
            );
        }
    }
    if meta.sha256.is_none() {
        eprintln!("tinycli: warning: could not fetch the published checksum; verifying size only");
    }

    let dir = models_dir();
    std::fs::create_dir_all(&dir)?;
    let dest = dir.join(file);
    if dest.exists() {
        check_size(&dest)?;
        return Ok(dest);
    }
    let tmp = dir.join(format!(".{file}.part"));

    let url = format!("https://huggingface.co/{repo}/resolve/main/{file}");
    println!("Downloading the model (one-time) to -> {}", dir.display());
    println!("  {url}");
    let client = reqwest::blocking::Client::new();
    let mut resp = client
        .get(&url)
        .send()
        .with_context(|| format!("failed to download {url}"))?;
    if !resp.status().is_success() {
        anyhow::bail!("download failed: HTTP {}", resp.status());
    }
    let total = resp.content_length().or(meta.size).unwrap_or(0);
    if total > MAX_MODEL_BYTES {
        anyhow::bail!("model is {} MB, over the 2 GB cap", total / (1024 * 1024));
    }
    let pb = indicatif::ProgressBar::new(total);
    pb.set_style(
        indicatif::ProgressStyle::default_bar()
            .template("  [{bar:40}] {percent}% ({bytes} / {total_bytes})")
            .unwrap_or_else(|_| indicatif::ProgressStyle::default_bar()),
    );

    let mut out = std::fs::File::create(&tmp)?;
    let mut downloaded: u64 = 0;
    let mut buf = [0u8; 64 * 1024];
    loop {
        match resp.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                downloaded += n as u64;
                if downloaded > MAX_MODEL_BYTES {
                    drop(out);
                    let _ = std::fs::remove_file(&tmp);
                    anyhow::bail!("download exceeded the 2 GB cap; removed partial file");
                }
                out.write_all(&buf[..n])?;
                pb.set_position(downloaded);
            }
            Err(e) => {
                drop(out);
                let _ = std::fs::remove_file(&tmp);
                return Err(e).context("download failed");
            }
        }
    }
    pb.finish_and_clear();
    drop(out);

    let size = check_size(&tmp)?;
    if let Some(expected) = meta.size {
        if size != expected {
            let _ = std::fs::remove_file(&tmp);
            anyhow::bail!(
                "downloaded size {size} != published size {expected}; removed partial file"
            );
        }
    }
    if let Some(expected) = &meta.sha256 {
        if expected.len() == 64 && expected.chars().all(|c| c.is_ascii_hexdigit()) {
            let mut hasher = Sha256::new();
            let mut f = std::fs::File::open(&tmp)?;
            let mut buf = [0u8; 1 << 20];
            loop {
                let n = f.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
            }
            let actual = hex(&hasher.finalize());
            if actual != *expected {
                let _ = std::fs::remove_file(&tmp);
                anyhow::bail!("SHA-256 mismatch for {file}; removed partial file");
            }
        }
    }
    std::fs::rename(&tmp, &dest)?;
    Ok(dest)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------------
// Public operations
// ---------------------------------------------------------------------------

/// First-run setup: resolve the spec (default if none), download if needed,
/// record it as active, and smoke-test it.
pub fn init(spec: Option<&str>) -> Result<PathBuf> {
    let spec = spec.unwrap_or(DEFAULT_MODEL_SPEC);
    let path = match resolve_spec(spec)? {
        Resolved::Local(p) => p,
        Resolved::Remote { repo, file } => download_hf(&repo, &file)?,
    };
    set_active_model(&path)?;
    // Smoke test: load the model and generate a few tokens.
    let loaded = LoadedModel::load(&path)?;
    let params = GenParams {
        temperature: 0.0,
        top_k: 40,
        top_p: 0.9,
        max_tokens: 16,
        n_ctx: 2048,
    };
    let mut text = String::new();
    let stats = loaded.generate(None, "The capital of France is", &params, &mut |piece| {
        text.push_str(piece);
    })?;
    println!(
        "smoke test: {:.1} tok/s — {:?}",
        stats.tokens as f64 / (stats.elapsed_ms as f64 / 1000.0),
        text.trim()
    );
    Ok(path)
}

/// Make a cached model (or a new spec) the active one. Stops the server
/// first — the loaded weights are for the old model.
pub fn use_model(name: &str) -> Result<PathBuf> {
    let path = match resolve_spec(name)? {
        Resolved::Local(p) => p,
        Resolved::Remote { repo, file } => download_hf(&repo, &file)?,
    };
    crate::server::stop_server().ok();
    set_active_model(&path)?;
    Ok(path)
}

// ---------------------------------------------------------------------------
// Generation (llama-cpp-2). Used by the server and by `init`'s smoke test.
// ---------------------------------------------------------------------------

pub struct GenStats {
    pub tokens: u32,
    pub elapsed_ms: u64,
}

/// A loaded model: backend + weights. The server holds one for its whole
/// lifetime; a fresh context is created per generation.
pub struct LoadedModel {
    backend: LlamaBackend,
    model: LlamaModel,
}

impl LoadedModel {
    pub fn load(path: &Path) -> Result<Self> {
        let backend = LlamaBackend::init().context("failed to init llama backend")?;
        let model = LlamaModel::load_from_file(&backend, path, &LlamaModelParams::default())
            .with_context(|| format!("failed to load model {}", path.display()))?;
        Ok(Self { backend, model })
    }

    /// Generate text. `system` is the task's prompt template; `user` is the
    /// task's input (e.g. the staged diff). The model's chat template is
    /// applied when one exists; otherwise the two are concatenated.
    /// Tokens are streamed to `on_token` as they are produced.
    pub fn generate(
        &self,
        system: Option<&str>,
        user: &str,
        params: &GenParams,
        on_token: &mut dyn FnMut(&str),
    ) -> Result<GenStats> {
        let start = std::time::Instant::now();
        let prompt = self.render_prompt(system, user);

        let vocab = self.model.vocab();
        let tokens = vocab.tokenize(prompt.as_bytes(), true, true);
        if tokens.len() as i32 > params.n_ctx - params.max_tokens {
            anyhow::bail!(
                "prompt is {} tokens, larger than the {}-token context window minus {} output tokens",
                tokens.len(),
                params.n_ctx,
                params.max_tokens
            );
        }

        let ctx_params =
            LlamaContextParams::default().with_n_ctx(NonZeroU32::new(params.n_ctx as u32));
        let mut ctx = self
            .model
            .new_context(&self.backend, ctx_params)
            .context("failed to create llama context")?;

        // Decode the prompt in chunks, requesting logits only on the last
        // token of the last chunk.
        let mut batch = LlamaBatch::new(512, 1);
        let mut pos: i32 = 0;
        for chunk in tokens.chunks(512) {
            batch.clear();
            for (i, &tok) in chunk.iter().enumerate() {
                let last_in_prompt = pos as usize + i + 1 == tokens.len();
                batch.add(tok, pos + i as i32, &[0], last_in_prompt)?;
            }
            ctx.decode(&mut batch).context("prompt decode failed")?;
            pos += chunk.len() as i32;
        }
        let n_prompt = tokens.len() as i32;

        let mut sampler = if params.temperature > 0.0 {
            // Locommit's sampling: top_k -> top_p -> temp -> dist.
            LlamaSampler::chain_simple([
                LlamaSampler::top_k(params.top_k),
                LlamaSampler::top_p(params.top_p, 1),
                LlamaSampler::temp(params.temperature),
                LlamaSampler::dist(seed()),
            ])
        } else {
            LlamaSampler::chain_simple([LlamaSampler::greedy()])
        };

        let mut streamer = Utf8Streamer::new();
        let mut generated: u32 = 0;
        let mut idx = n_prompt - 1;
        while generated < params.max_tokens as u32 {
            let token = sampler.sample(&mut ctx, idx);
            if vocab.is_eog(token) {
                break;
            }
            if let Some(piece) = streamer.push(&vocab.token_to_piece(token, false, None)) {
                on_token(&piece);
            }
            generated += 1;

            batch.clear();
            batch.add(token, pos, &[0], true)?;
            ctx.decode(&mut batch).context("decode failed")?;
            pos += 1;
            idx = 0;
        }
        if let Some(piece) = streamer.finish() {
            on_token(&piece);
        }

        Ok(GenStats {
            tokens: generated,
            elapsed_ms: start.elapsed().as_millis() as u64,
        })
    }

    fn render_prompt(&self, system: Option<&str>, user: &str) -> String {
        if let Some(system) = system {
            if let Ok(tmpl) = self.model.chat_template(None) {
                let messages = [
                    LlamaChatMessage::new("system".to_string(), system.to_string()),
                    LlamaChatMessage::new("user".to_string(), user.to_string()),
                ];
                let messages: Vec<_> = messages.into_iter().filter_map(|m| m.ok()).collect();
                if messages.len() == 2 {
                    if let Ok(rendered) = self.model.apply_chat_template(&tmpl, &messages, true) {
                        return rendered;
                    }
                }
            }
            return format!("{system}\n\n{user}");
        }
        user.to_string()
    }
}

fn seed() -> u32 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| (d.as_nanos() & 0xffff_ffff) as u32)
        .unwrap_or(0x9e37_79b9)
}

/// Buffers token bytes until they form complete UTF-8, so a multi-byte
/// character split across two tokens is never emitted half-formed.
struct Utf8Streamer {
    pending: Vec<u8>,
}

impl Utf8Streamer {
    fn new() -> Self {
        Self {
            pending: Vec::new(),
        }
    }

    /// Feed token bytes; returns a complete string when the pending bytes
    /// form valid UTF-8, or None while a character is still incomplete.
    fn push(&mut self, bytes: &[u8]) -> Option<String> {
        self.pending.extend_from_slice(bytes);
        match std::str::from_utf8(&self.pending) {
            Ok(s) => {
                let out = s.to_string();
                self.pending.clear();
                Some(out)
            }
            Err(e) => {
                if e.error_len().is_some() {
                    // Invalid bytes (not just incomplete): emit lossily and move on.
                    let out = String::from_utf8_lossy(&self.pending).into_owned();
                    self.pending.clear();
                    Some(out)
                } else {
                    None
                }
            }
        }
    }

    fn finish(&mut self) -> Option<String> {
        if self.pending.is_empty() {
            None
        } else {
            let out = String::from_utf8_lossy(&self.pending).into_owned();
            self.pending.clear();
            Some(out)
        }
    }
}
