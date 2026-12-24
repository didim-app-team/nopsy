//! 벤더링된 gRPC 스키마와 생성 코드. 설계: `DESIGN.md`.

/// RSMD(`rbln_services.proto`).
#[allow(non_camel_case_types, clippy::all)]
pub mod rblnservices {
    tonic::include_proto!("rblnservices");
}

/// Kubelet PodResources v1 부분집합.
#[allow(clippy::all)]
pub mod podresources {
    tonic::include_proto!("v1");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_types_have_expected_fields() {
        let info = rblnservices::DeviceInfo {
            name: "rbln0".into(),
            uuid: "u".into(),
            ..Default::default()
        };
        assert_eq!(info.name, "rbln0");
        assert_eq!(rblnservices::EventSource::TdrEvent as i32, 2);
        assert_eq!(rblnservices::EventSource::RsdHardReset as i32, 1);
        let r = podresources::ListPodResourcesResponse::default();
        assert!(r.pod_resources.is_empty());
    }
}
