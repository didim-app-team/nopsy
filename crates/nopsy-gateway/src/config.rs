use std::collections::HashMap;

use nopsy_common::{Endpoint, ModelSpec, VirtualKey};
use serde::Deserialize;

/// `gateway.yaml`. 모델 카탈로그·키는 별도 파일(`models.yaml`, `keys.yaml`).
#[derive(Debug, Deserialize)]
pub struct GatewayConfig {
    pub listen: String,
    pub keys_file: String,
    pub models_file: String,
    /// 모델명 → 업스트림 base URL 목록 (M2.2 이후 telemetry 기반 라우팅으로 대체).
    pub endpoints: HashMap<String, Vec<String>>,
    /// 인증 없는 `/metrics` 리스너 (ClusterIP/localhost 전용). 생략하면 열지 않는다.
    #[serde(default)]
    pub metrics_listen: Option<String>,
    /// 쿼터·사용량 저장소. 생략하면 쿼터를 적용하지 않는다(개발 모드).
    #[serde(default)]
    pub valkey_url: Option<String>,
    /// 무인증 내부 Ollama 리스너 (ClusterIP/localhost 전용). 생략하면 열지 않는다.
    #[serde(default)]
    pub internal_ollama: Option<InternalOllama>,
}

#[derive(Debug, Deserialize)]
pub struct InternalOllama {
    pub listen: String,
    pub default_key_id: String,
}

impl GatewayConfig {
    pub fn endpoint_table(&self) -> Vec<(String, Vec<Endpoint>)> {
        self.endpoints
            .iter()
            .map(|(model, urls)| {
                let eps = urls
                    .iter()
                    .enumerate()
                    .map(|(i, u)| Endpoint {
                        id: format!("{model}-{i}"),
                        base_url: u.clone(),
                        pool: model.clone(),
                    })
                    .collect();
                (model.clone(), eps)
            })
            .collect()
    }
}

pub fn load_keys(path: &str) -> Result<Vec<VirtualKey>, String> {
    let s = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    serde_yaml::from_str(&s).map_err(|e| format!("{path}: {e}"))
}

pub fn load_models(path: &str) -> Result<Vec<ModelSpec>, String> {
    let s = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    serde_yaml::from_str(&s).map_err(|e| format!("{path}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gateway_yaml_and_builds_endpoint_table() {
        let c: GatewayConfig = serde_yaml::from_str(
            "listen: 0.0.0.0:8080\nkeys_file: k.yaml\nmodels_file: m.yaml\nendpoints:\n  exaone: [\"http://a:8000\"]\n",
        )
        .unwrap();
        let t = c.endpoint_table();
        assert_eq!(t[0].0, "exaone");
        assert_eq!(t[0].1[0].base_url, "http://a:8000");
    }
}
