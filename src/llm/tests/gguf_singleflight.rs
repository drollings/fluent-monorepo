//! Singleflight proving ground: concurrent embeds coalesce to one load and one
//! fallback reload, and fan-out preserves order plus truncation.

use super::*;
use std::collections::HashMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Default)]
pub(crate) struct SingleCalls {
    model_loads: AtomicUsize,
    texts: Mutex<Vec<String>>,
}

struct SingleOptions {
    fail_first_model: bool,
}

struct SingleContext {
    calls: Arc<SingleCalls>,
}

#[async_trait::async_trait]
impl GgufEmbeddingContext for SingleContext {
    async fn embedding_for(&self, text: &str) -> Result<Vec<f32>, EmbeddingError> {
        tokio::task::yield_now().await;
        self.calls.texts.lock().unwrap().push(text.to_string());
        Ok(vec![text.len() as f32, 1.0])
    }
    async fn dispose(&self) -> Result<(), EmbeddingError> {
        Ok(())
    }
}

struct SingleModel {
    calls: Arc<SingleCalls>,
    #[allow(dead_code)]
    options: Arc<SingleOptions>,
}

#[async_trait::async_trait]
impl GgufModel for SingleModel {
    fn train_context_size(&self) -> Option<usize> {
        Some(200)
    }
    fn tokenize(&self, text: &str) -> Option<Vec<String>> {
        Some(text.chars().map(String::from).collect())
    }
    fn detokenize(&self, tokens: &[String]) -> Option<String> {
        Some(tokens.concat())
    }
    async fn create_embedding_context(
        &self,
        _options: &GgufContextOptions,
    ) -> Result<Box<dyn GgufEmbeddingContext>, EmbeddingError> {
        Ok(Box::new(SingleContext {
            calls: Arc::clone(&self.calls),
        }))
    }
    async fn dispose(&self) -> Result<(), EmbeddingError> {
        Ok(())
    }
}

struct SingleLlama {
    calls: Arc<SingleCalls>,
    options: Arc<SingleOptions>,
}

#[async_trait::async_trait]
impl GgufLlamaInstance for SingleLlama {
    fn uses_gpu(&self) -> bool {
        false
    }
    fn cpu_math_cores(&self) -> u32 {
        8
    }
    fn vram_free_bytes(&self) -> Option<u64> {
        None
    }
    async fn load_model(
        &self,
        _path: &std::path::Path,
        _gpu_layers: Option<u32>,
    ) -> Result<Box<dyn GgufModel>, EmbeddingError> {
        let attempt = self.calls.model_loads.fetch_add(1, Ordering::Relaxed);
        if self.options.fail_first_model && attempt == 0 {
            return Err(EmbeddingError::RequestFailed("model GPU failure".into()));
        }
        Ok(Box::new(SingleModel {
            calls: Arc::clone(&self.calls),
            options: Arc::clone(&self.options),
        }))
    }
    async fn dispose(&self) -> Result<(), EmbeddingError> {
        Ok(())
    }
}

struct SingleModule {
    calls: Arc<SingleCalls>,
    options: Arc<SingleOptions>,
}

#[async_trait::async_trait]
impl GgufRuntimeModule for SingleModule {
    async fn get_llama(
        &self,
        _gpu: GpuSelection,
    ) -> Result<Box<dyn GgufLlamaInstance>, EmbeddingError> {
        Ok(Box::new(SingleLlama {
            calls: Arc::clone(&self.calls),
            options: Arc::clone(&self.options),
        }))
    }
}

struct SingleLoader {
    calls: Arc<SingleCalls>,
    options: Arc<SingleOptions>,
}

#[async_trait::async_trait]
impl GgufRuntimeLoader for SingleLoader {
    async fn load_module(&self) -> Result<Box<dyn GgufRuntimeModule>, EmbeddingError> {
        Ok(Box::new(SingleModule {
            calls: Arc::clone(&self.calls),
            options: Arc::clone(&self.options),
        }))
    }
}

struct SingleResolver {
    model_path: PathBuf,
    cache_dir: PathBuf,
}

#[async_trait::async_trait]
impl GgufArtifactResolver for SingleResolver {
    async fn resolve(
        &self,
        request: &GgufArtifactRequest<'_>,
    ) -> Result<GgufResolvedArtifacts, EmbeddingError> {
        let mut paths = HashMap::new();
        paths.insert(
            request.artifacts[0].path.clone(),
            self.model_path.to_string_lossy().into_owned(),
        );
        Ok(GgufResolvedArtifacts {
            source: request.sources[0].clone(),
            directory: self.cache_dir.to_string_lossy().into_owned(),
            paths,
        })
    }
}

fn single_entry() -> CatalogEntry {
    CatalogEntry {
        reference: "local/test-model",
        backend: EmbeddingBackend::LlamaCpp,
        provider: "local",
        model: "test-model",
        dimension: 2,
        metric: "cosine",
        max_batch_size: 8,
        uri: Some("hf:test/model/model.gguf#hf-revision"),
        cache_file: Some("hf_test_model.gguf"),
        sources: Some(crate::catalog::ArtifactSources {
            hugging_face: crate::catalog::ArtifactMirror("test/model", "hf-revision"),
            model_scope: crate::catalog::ArtifactMirror("mirror/test-model", "ms-revision"),
        }),
        artifacts: &[crate::catalog::PinnedArtifact {
            path: "model.gguf",
            size: 100,
            sha256: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        }],
        context_size: Some(8),
        format: Some("embeddinggemma"),
        kind: None,
        default_endpoint: None,
        max_input_tokens: None,
        max_image_bytes: None,
        dtype: None,
        pooling: None,
        normalize: false,
        query_prefix: None,
        document_prefix: None,
        model_file: None,
        embedding_tensor: None,
        tokenizer_file: None,
        default_concurrency: None,
    }
}

pub(crate) fn build_single_with_device(
    fail_first: bool,
    device: Device,
) -> (GgufEmbedding, Arc<SingleCalls>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let model_path = dir.path().join("model.gguf");
    std::fs::write(&model_path, b"GGUFpayload").expect("write");
    // Leak the dir so the model file outlives the embedding call.
    let dir_path = dir.path().to_path_buf();
    std::mem::forget(dir);
    let calls = Arc::new(SingleCalls::default());
    let options = Arc::new(SingleOptions {
        fail_first_model: fail_first,
    });
    let deps = GgufDependencies {
        loader: Arc::new(SingleLoader {
            calls: Arc::clone(&calls),
            options: Arc::clone(&options),
        }),
        resolver: Arc::new(SingleResolver {
            model_path,
            cache_dir: dir_path.clone(),
        }),
    };
    let model = GgufEmbedding::new(
        &single_entry(),
        GgufModelOptions {
            model_cache_dir: Some(dir_path),
            device,
        },
        deps,
    )
    .expect("model")
    .with_max_parallel_embeds(Some(4));
    (model, calls)
}

pub(crate) fn build_single(fail_first: bool) -> (GgufEmbedding, Arc<SingleCalls>) {
    build_single_with_device(fail_first, Device::Cpu)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_initial_load_runs_once() {
    let (model, calls) = build_single(false);
    let model = Arc::new(model);
    let mut handles = Vec::new();
    for i in 0..8 {
        let m = Arc::clone(&model);
        handles.push(tokio::spawn(async move {
            m.embed_texts(&[format!("hello {i}")], EmbedPurpose::Document, None)
                .await
                .expect("embed")
        }));
    }
    let mut total = 0;
    for h in handles {
        total += h.await.expect("join").vectors.len();
    }
    assert_eq!(total, 8);
    assert_eq!(
        calls.model_loads.load(Ordering::Relaxed),
        1,
        "singleflight: one load for eight concurrent embeds"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_gpu_failure_reloads_once() {
    let (model, calls) = build_single_with_device(true, Device::Auto);
    let model = Arc::new(model);
    let mut handles = Vec::new();
    for i in 0..4 {
        let m = Arc::clone(&model);
        handles.push(tokio::spawn(async move {
            m.embed_texts(&[format!("fallback {i}")], EmbedPurpose::Document, None)
                .await
                .expect("embed")
        }));
    }
    for h in handles {
        h.await.expect("join");
    }
    assert_eq!(
        calls.model_loads.load(Ordering::Relaxed),
        2,
        "one initial failure plus one fallback reload"
    );
}

#[tokio::test]
async fn fanout_preserves_order_and_truncation() {
    let (model, _calls) = build_single(false);
    let texts = vec![
        "a".to_string(),
        "bb".to_string(),
        "ccc".to_string(),
        "dddd".to_string(),
    ];
    let result = model
        .embed_texts(&texts, EmbedPurpose::Document, None)
        .await
        .expect("embed");
    assert_eq!(result.vectors.len(), 4);
    let lens: Vec<f32> = result.vectors.iter().map(|v| v[0]).collect();
    let mut sorted = lens.clone();
    sorted.sort_by(f32::total_cmp);
    assert_eq!(lens, sorted, "lengths grow with input order {lens:?}");
}
