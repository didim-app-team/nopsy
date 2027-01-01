use serde::{Deserialize, Serialize};

/// `keys.yaml` 항목 (ARCHITECTURE.md §3.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualKey {
    pub key_id: String,
    pub tenant_id: String,
    pub secret_sha256: String,
    #[serde(default)]
    pub allowed_models: Vec<String>,
    pub rpm_limit: u32,
    pub tpm_limit: u64,
    pub max_concurrent_streams: u32,
    /// 생략 또는 0 = 무제한.
    #[serde(default)]
    pub daily_token_budget: Option<u64>,
    #[serde(default)]
    pub guard_policy_id: Option<String>,
    #[serde(default)]
    pub semantic_cache_enabled: bool,
    /// 생략하거나 `true`면 Vault 가명화·복원. `aura + nopsy` 홉 키만 `false`.
    #[serde(default = "default_true")]
    pub vault_roundtrip: bool,
}

fn default_true() -> bool {
    true
}

impl VirtualKey {
    /// 클라이언트가 요청한 이름(가상 모델 포함)이 허용 목록에 있는가.
    pub fn allows_model(&self, requested: &str) -> bool {
        self.allowed_models.iter().any(|m| m == requested)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_key_and_checks_allowed_models() {
        let y = "key_id: vk_1\ntenant_id: t\nsecret_sha256: ab\nallowed_models: [a, auto-chat]\n\
                 rpm_limit: 1\ntpm_limit: 2\nmax_concurrent_streams: 3\n";
        let k: VirtualKey = serde_yaml::from_str(y).unwrap();
        assert!(k.allows_model("auto-chat"));
        assert!(!k.allows_model("b"));
        assert_eq!(k.daily_token_budget, None);
        assert!(!k.semantic_cache_enabled);
        assert!(k.vault_roundtrip);
        let hop: VirtualKey = serde_yaml::from_str(&format!("{y}vault_roundtrip: false\n")).unwrap();
        assert!(!hop.vault_roundtrip);
    }
}
