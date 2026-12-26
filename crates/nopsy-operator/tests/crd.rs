//! 배포 매니페스트의 CRD가 Rust 타입과 일치하는지 확인한다(`UPDATE_CRD=1`로 갱신).

use std::path::Path;

use kube::CustomResourceExt;
use nopsy_operator::crd::NopsyModel;
use nopsy_operator::profile::NopsyProfile;

fn assert_crd(file: &str, want: String) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../deploy/k8s/base/crd/{file}"));
    if std::env::var("UPDATE_CRD").is_ok() {
        std::fs::write(&path, &want).unwrap();
    }
    let got = std::fs::read_to_string(&path).expect("CRD 매니페스트 없음 (UPDATE_CRD=1)");
    assert_eq!(
        got, want,
        "CRD가 오래됨: UPDATE_CRD=1 cargo test -p nopsy-operator --test crd"
    );
}

#[test]
fn deployed_crd_matches_rust_types() {
    assert_crd(
        "nopsymodels.nopsy.ai.yaml",
        serde_yaml::to_string(&NopsyModel::crd()).unwrap(),
    );
    assert_crd(
        "nopsyprofiles.nopsy.ai.yaml",
        serde_yaml::to_string(&NopsyProfile::crd()).unwrap(),
    );
}

#[test]
fn crd_identity() {
    let crd = NopsyModel::crd();
    assert_eq!(crd.spec.group, "nopsy.ai");
    assert_eq!(crd.spec.names.kind, "NopsyModel");
    assert_eq!(crd.spec.scope, "Namespaced");
    assert_eq!(crd.spec.versions[0].name, "v1alpha1");
    assert!(crd.spec.versions[0].subresources.as_ref().unwrap().status.is_some());
}
