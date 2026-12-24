//! `observedSpecHash` (ARCHITECTURE.md §3.10).

use sha2::{Digest, Sha256};

use crate::crd::NopsyModelSpec;

/// `SHA256(image ‖ source ‖ npu ‖ engine ‖ task [‖ disaggregation(replicas 제외)])`. 복제 수·모달리티·리소스·캐시 크기는 Warm-up을 다시 돌릴 사유가 아니다.
pub fn observed_spec_hash(spec: &NopsyModelSpec) -> String {
    let mut canonical = serde_json::to_vec(&(&spec.image, &spec.source, &spec.npu, &spec.engine, spec.task))
        .expect("spec is serializable");
    if let Some(d) = &spec.disaggregation {
        // 역할별 replicas는 스케일일 뿐 Warm-up 사유가 아니다.
        let mut d = d.clone();
        d.prefill.replicas = 0;
        d.decode.replicas = 0;
        canonical.extend(serde_json::to_vec(&d).expect("spec is serializable"));
    }
    Sha256::digest(canonical).iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validate::tests::{ATOM_CHAT, spec};

    #[test]
    fn hash_covers_warmup_relevant_fields_only() {
        let base = observed_spec_hash(&spec(ATOM_CHAT));
        assert_eq!(base.len(), 64);
        assert_eq!(base, observed_spec_hash(&spec(ATOM_CHAT)));
        // 복제 수·캐시 크기·리소스는 해시에 영향 없음.
        let same = ATOM_CHAT
            .replace("replicas: 2", "replicas: 5")
            .replace("200Gi", "400Gi");
        assert_eq!(base, observed_spec_hash(&spec(&same)));
        for (from, to) in [
            ("abc123", "def456"),
            ("rbln-serve:0.12.1", "rbln-serve:0.13.0"),
            ("maxNumSeqs: 4", "maxNumSeqs: 8"),
            ("devicesPerReplica: 8", "devicesPerReplica: 4"),
            ("task: chat", "task: embedding"),
        ] {
            assert_ne!(base, observed_spec_hash(&spec(&ATOM_CHAT.replace(from, to))), "{from}");
        }
    }
}
