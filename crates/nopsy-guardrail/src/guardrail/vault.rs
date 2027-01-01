//! 요청 단위 PII Vault. 입력에서 가명화한 값을 출력 복원용으로만 메모리에 보관하고, 요청이 끝나면 소거한다.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Mutex;

use hmac::{Hmac, Mac};
use sha2::Sha256;
use zeroize::{Zeroize, Zeroizing};

pub struct Vault {
    key: Zeroizing<[u8; 32]>,
    map: Mutex<HashMap<String, Zeroizing<String>>>,
}

impl Default for Vault {
    fn default() -> Self {
        Self::new()
    }
}

impl Vault {
    pub fn new() -> Self {
        let mut key = Zeroizing::new([0u8; 32]);
        getrandom::fill(key.as_mut()).expect("OS 난수 생성기를 사용할 수 없다");
        Self {
            key,
            map: Mutex::new(HashMap::new()),
        }
    }

    /// `[[PII:TYPE:HEX12]]` 형태의 결정론적 토큰(같은 요청 안에서 같은 값 → 같은 토큰)을 만들고 원문을 보관한다.
    pub fn tokenize(&self, entity: &str, value: &str) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(self.key.as_ref()).expect("HMAC은 임의 길이 키를 받는다");
        mac.update(entity.as_bytes());
        mac.update(&[0]);
        mac.update(value.as_bytes());
        let tag = mac.finalize().into_bytes();
        let mut token = format!("[[PII:{entity}:");
        for b in &tag[..6] {
            let _ = write!(token, "{b:02x}");
        }
        token.push_str("]]");
        self.map
            .lock()
            .unwrap()
            .entry(token.clone())
            .or_insert_with(|| Zeroizing::new(value.to_string()));
        token
    }

    pub fn restore(&self, token: &str) -> Option<String> {
        self.map.lock().unwrap().get(token).map(|v| v.to_string())
    }

    pub fn len(&self) -> usize {
        self.map.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 보관한 원문을 즉시 소거한다.
    pub fn wipe(&self) {
        let mut m = self.map.lock().unwrap();
        for v in m.values_mut() {
            v.zeroize();
        }
        m.clear();
    }
}

impl Drop for Vault {
    fn drop(&mut self) {
        self.wipe();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_deterministic_per_vault_and_restorable() {
        let v = Vault::new();
        let a = v.tokenize("EMAIL", "a@b.com");
        assert_eq!(a, v.tokenize("EMAIL", "a@b.com"));
        assert_ne!(a, v.tokenize("EMAIL", "c@d.com"));
        assert_ne!(a, v.tokenize("KR_PHONE", "a@b.com"), "엔티티 타입이 토큰에 반영된다");
        assert!(a.starts_with("[[PII:EMAIL:") && a.ends_with("]]"));
        assert_eq!(a.len(), "[[PII:EMAIL:".len() + 12 + 2);
        assert_eq!(v.restore(&a).as_deref(), Some("a@b.com"));
        assert_eq!(v.restore("[[PII:EMAIL:000000000000]]"), None);
    }

    #[test]
    fn different_vaults_use_different_keys() {
        let (v1, v2) = (Vault::new(), Vault::new());
        assert_ne!(v1.tokenize("EMAIL", "a@b.com"), v2.tokenize("EMAIL", "a@b.com"));
    }

    #[test]
    fn wipe_and_drop_clear_originals() {
        let v = Vault::new();
        let t = v.tokenize("EMAIL", "a@b.com");
        v.wipe();
        assert!(v.is_empty());
        assert_eq!(v.restore(&t), None);
    }
}
