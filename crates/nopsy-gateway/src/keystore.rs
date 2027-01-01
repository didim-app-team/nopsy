use std::collections::HashMap;
use std::sync::Arc;

use arc_swap::ArcSwap;
use nopsy_common::{KeyStore, VirtualKey};
use sha2::{Digest, Sha256};

pub fn hash_secret(secret: &str) -> String {
    Sha256::digest(secret.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// 토큰 `nopsy_<key_id>_<secret>`을 `(key_id, secret)`으로 분해한다.
pub fn parse_token(token: &str) -> Option<(&str, &str)> {
    token.strip_prefix("nopsy_")?.rsplit_once('_')
}

type KeyTable = HashMap<String, Arc<VirtualKey>>;

fn table(keys: Vec<VirtualKey>) -> KeyTable {
    keys.into_iter().map(|k| (k.key_id.clone(), Arc::new(k))).collect()
}

/// `ArcSwap` 테이블 기반 `KeyStore`. `replace()`로 무중단 교체한다.
pub struct StaticKeyStore {
    keys: ArcSwap<KeyTable>,
}

impl StaticKeyStore {
    pub fn new(keys: Vec<VirtualKey>) -> Self {
        Self {
            keys: ArcSwap::from_pointee(table(keys)),
        }
    }

    pub fn replace(&self, keys: Vec<VirtualKey>) {
        self.keys.store(Arc::new(table(keys)));
    }

    /// `keys.yaml`을 다시 읽는다. 실패하면 기존 테이블을 유지하고 오류를 반환한다.
    pub fn reload_from(&self, path: &std::path::Path) -> Result<usize, String> {
        let keys = crate::config::load_keys(&path.to_string_lossy())?;
        let n = keys.len();
        self.replace(keys);
        Ok(n)
    }
}

impl KeyStore for StaticKeyStore {
    fn authenticate(&self, bearer_token: &str) -> Option<Arc<VirtualKey>> {
        let (id, secret) = parse_token(bearer_token)?;
        let table = self.keys.load();
        let key = table.get(id)?;
        ct_eq(&hash_secret(secret), &key.secret_sha256).then(|| key.clone())
    }

    fn get(&self, key_id: &str) -> Option<Arc<VirtualKey>> {
        self.keys.load().get(key_id).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_token() {
        assert_eq!(parse_token("nopsy_vk_01j_abc"), Some(("vk_01j", "abc")));
        assert_eq!(parse_token("sk-123"), None);
    }

    fn key(id: &str, secret: &str) -> VirtualKey {
        VirtualKey {
            key_id: id.into(),
            tenant_id: "t".into(),
            secret_sha256: hash_secret(secret),
            allowed_models: vec![],
            rpm_limit: 1,
            tpm_limit: 1,
            max_concurrent_streams: 1,
            daily_token_budget: None,
            guard_policy_id: None,
            semantic_cache_enabled: false,
            vault_roundtrip: true,
        }
    }

    #[test]
    fn replace_swaps_table_without_downtime() {
        let s = StaticKeyStore::new(vec![key("vk_a", "one")]);
        assert!(s.authenticate("nopsy_vk_a_one").is_some());
        s.replace(vec![key("vk_a", "two"), key("vk_b", "x")]);
        assert!(s.authenticate("nopsy_vk_a_one").is_none(), "회전된 시크릿은 즉시 무효");
        assert!(s.authenticate("nopsy_vk_a_two").is_some());
        assert!(s.get("vk_b").is_some());
    }

    #[test]
    fn failed_reload_keeps_old_table() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("keys.yaml");
        std::fs::write(&f, serde_yaml::to_string(&vec![key("vk_a", "one")]).unwrap()).unwrap();
        let s = StaticKeyStore::new(vec![]);
        assert_eq!(s.reload_from(&f), Ok(1));
        std::fs::write(&f, "not: [valid").unwrap();
        assert!(s.reload_from(&f).is_err());
        assert!(s.authenticate("nopsy_vk_a_one").is_some());
    }

    #[test]
    fn hash_is_sha256_hex() {
        assert_eq!(
            hash_secret("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
