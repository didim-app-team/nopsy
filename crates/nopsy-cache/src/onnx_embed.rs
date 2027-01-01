//! `ml-onnx` feature: `ort` + `tokenizers` 기반 로컬 임베딩(`multilingual-e5-small` INT8 등 가정).
//! 모델·토크나이저 파일은 볼륨으로 마운트한다(ROADMAP §3 항목 1).

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use nopsy_common::Embedder;
use ort::environment::Environment;
use ort::session::Session;
use ort::value::Tensor;
use tokenizers::{Tokenizer, TruncationParams};

use super::semantic::SemanticConfig;

struct Inner {
    _env: Environment,
    tokenizer: Tokenizer,
    sessions: Vec<Mutex<Session>>,
    next: AtomicUsize,
    wants_token_type_ids: bool,
    prefix: String,
}

pub struct OrtEmbedder(Arc<Inner>);

impl OrtEmbedder {
    pub fn load(cfg: &SemanticConfig) -> Result<Self, String> {
        let mut tok =
            Tokenizer::from_file(&cfg.tokenizer_path).map_err(|e| format!("tokenizer {}: {e}", cfg.tokenizer_path))?;
        tok.with_truncation(Some(TruncationParams {
            max_length: cfg.max_tokens,
            ..TruncationParams::default()
        }))
        .map_err(|e| e.to_string())?;
        let env = ort::init_from(Path::new(&cfg.onnxruntime_lib))
            .map_err(|e| format!("libonnxruntime {}: {e}", cfg.onnxruntime_lib))?
            .build()
            .map_err(|e| e.to_string())?;
        let mut pool = Vec::new();
        for _ in 0..cfg.sessions.max(1) {
            let mut b = Session::builder(&env)
                .map_err(|e| e.to_string())?
                .with_intra_threads(1)
                .map_err(|e| e.to_string())?;
            pool.push(Mutex::new(
                b.commit_from_file(&cfg.model_path)
                    .map_err(|e| format!("onnx {}: {e}", cfg.model_path))?,
            ));
        }
        let wants_token_type_ids = pool[0]
            .lock()
            .unwrap()
            .inputs()
            .iter()
            .any(|i| i.name() == "token_type_ids");
        Ok(Self(Arc::new(Inner {
            _env: env,
            tokenizer: tok,
            sessions: pool,
            next: AtomicUsize::new(0),
            wants_token_type_ids,
            prefix: cfg.query_prefix.clone(),
        })))
    }
}

impl Inner {
    fn embed(&self, text: &str) -> Result<Vec<f32>, String> {
        let enc = self
            .tokenizer
            .encode(format!("{}{text}", self.prefix), true)
            .map_err(|e| e.to_string())?;
        let n = enc.get_ids().len() as i64;
        let ids: Vec<i64> = enc.get_ids().iter().map(|&x| x as i64).collect();
        let mask: Vec<i64> = enc.get_attention_mask().iter().map(|&x| x as i64).collect();
        let slot = self.next.fetch_add(1, Ordering::Relaxed) % self.sessions.len();
        let mut session = self.sessions[slot].lock().unwrap();
        let mut inputs = vec![
            (
                "input_ids",
                Tensor::from_array(([1i64, n], ids))
                    .map_err(|e| e.to_string())?
                    .into_dyn(),
            ),
            (
                "attention_mask",
                Tensor::from_array(([1i64, n], mask.clone()))
                    .map_err(|e| e.to_string())?
                    .into_dyn(),
            ),
        ];
        if self.wants_token_type_ids {
            inputs.push((
                "token_type_ids",
                Tensor::from_array(([1i64, n], vec![0i64; n as usize]))
                    .map_err(|e| e.to_string())?
                    .into_dyn(),
            ));
        }
        let outputs = session.run(inputs).map_err(|e| e.to_string())?;
        let (shape, data) = outputs[0].try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
        pool_and_normalize(data, shape.len(), &mask).ok_or_else(|| "unexpected embedding output shape".to_string())
    }
}

/// `[1, n, hidden]` 토큰 임베딩은 어텐션 마스크 평균 풀링, `[1, hidden]` 문장 임베딩은 그대로 쓰고 L2 정규화한다.
pub(crate) fn pool_and_normalize(data: &[f32], rank: usize, mask: &[i64]) -> Option<Vec<f32>> {
    let pooled: Vec<f32> = match rank {
        2 => data.to_vec(),
        3 => {
            let n = mask.len();
            if n == 0 || !data.len().is_multiple_of(n) {
                return None;
            }
            let hidden = data.len() / n;
            let count = mask.iter().filter(|m| **m != 0).count().max(1) as f32;
            let mut out = vec![0.0f32; hidden];
            for (t, m) in mask.iter().enumerate() {
                if *m != 0 {
                    for (o, v) in out.iter_mut().zip(&data[t * hidden..(t + 1) * hidden]) {
                        *o += v;
                    }
                }
            }
            out.iter_mut().for_each(|v| *v /= count);
            out
        }
        _ => return None,
    };
    let norm = pooled.iter().map(|x| x * x).sum::<f32>().sqrt();
    (norm > 0.0).then(|| pooled.iter().map(|x| x / norm).collect())
}

#[async_trait]
impl Embedder for OrtEmbedder {
    async fn embed(&self, text: &str) -> Result<Vec<f32>, String> {
        let (inner, text) = (self.0.clone(), text.to_string());
        tokio::task::spawn_blocking(move || inner.embed(&text))
            .await
            .map_err(|e| e.to_string())?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mean_pooling_respects_mask_and_normalizes() {
        // 3 토큰(마지막은 패딩), hidden=2: 평균([3,0],[0,4]) = [1.5,2] → 정규화 [0.6,0.8]
        let data = [3.0, 0.0, 0.0, 4.0, 9.0, 9.0];
        let v = pool_and_normalize(&data, 3, &[1, 1, 0]).unwrap();
        assert!((v[0] - 0.6).abs() < 1e-6 && (v[1] - 0.8).abs() < 1e-6, "{v:?}");
        let v = pool_and_normalize(&[3.0, 4.0], 2, &[1]).unwrap();
        assert!((v[0] - 0.6).abs() < 1e-6);
        assert!(pool_and_normalize(&[0.0, 0.0], 2, &[1]).is_none());
        assert!(pool_and_normalize(&[1.0], 1, &[1]).is_none());
        assert!(
            pool_and_normalize(&[1.0, 2.0, 3.0], 3, &[1, 1]).is_none(),
            "길이 불일치"
        );
    }

    /// 실제 모델 스모크: `NOPSY_TEST_EMBED_MODEL`·`NOPSY_TEST_EMBED_TOKENIZER`·`ORT_DYLIB_PATH` 필요.
    #[tokio::test]
    #[ignore = "needs a real INT8 ONNX embedding model + libonnxruntime"]
    async fn real_model_embeds_similar_korean_queries_close() {
        let cfg: SemanticConfig = serde_yaml::from_str(&format!(
            "onnxruntime_lib: {}\nmodel_path: {}\ntokenizer_path: {}\nquery_prefix: 'query: '\n",
            std::env::var("ORT_DYLIB_PATH").unwrap(),
            std::env::var("NOPSY_TEST_EMBED_MODEL").unwrap(),
            std::env::var("NOPSY_TEST_EMBED_TOKENIZER").unwrap(),
        ))
        .unwrap();
        let e = OrtEmbedder::load(&cfg).unwrap();
        let cos = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>();
        let (a, b, c) = (
            e.embed("러스트 언어가 뭐야?").await.unwrap(),
            e.embed("Rust 프로그래밍 언어를 설명해 줘").await.unwrap(),
            e.embed("오늘 서울 날씨 알려줘").await.unwrap(),
        );
        assert!(cos(&a, &b) > cos(&a, &c));
    }
}
