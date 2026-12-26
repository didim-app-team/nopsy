//! Kubernetes 정본 리소스 입출력(`Secret`, `ConfigMap`, `NopsyModel`, `Pod`).

use std::collections::BTreeMap;

use k8s_openapi::api::core::v1::{ConfigMap, Pod, Secret};
use kube::api::{Patch, PatchParams};
use kube::{
    Api, Client,
    api::{DeleteParams, ListParams, PostParams},
};
use nopsy_common::{ModelSpec, VirtualKey, VirtualModel, VirtualModelsFile};
use nopsy_operator::crd::NopsyModel;
use nopsy_operator::profile::NopsyProfile;

use crate::error::AdminError;

pub const KEYS_DATA_KEY: &str = "keys.yaml";
pub const ROUTING_DATA_KEY: &str = "virtual_models.yaml";
pub const CATALOG_DATA_KEY: &str = "models.yaml";

#[derive(Clone)]
pub struct KubeStore {
    pub client: Client,
    pub namespace: String,
    pub keys_secret: String,
    pub routing_cm: String,
    pub catalog_cm: String,
    pub placement_specs_cm: String,
}

impl KubeStore {
    pub fn new(
        client: Client,
        namespace: impl Into<String>,
        keys_secret: impl Into<String>,
        routing_cm: impl Into<String>,
        catalog_cm: impl Into<String>,
        placement_specs_cm: impl Into<String>,
    ) -> Self {
        Self {
            client,
            namespace: namespace.into(),
            keys_secret: keys_secret.into(),
            routing_cm: routing_cm.into(),
            catalog_cm: catalog_cm.into(),
            placement_specs_cm: placement_specs_cm.into(),
        }
    }

    pub fn map_kube_err(e: kube::Error) -> AdminError {
        match e {
            kube::Error::Api(st) if st.code == 404 => AdminError::NotFound(st.message),
            kube::Error::Api(st) if st.code == 409 => AdminError::Conflict(st.message),
            kube::Error::Api(st) if st.code == 400 || st.code == 422 => AdminError::ValidationFailed {
                message: st.message.clone(),
                details: vec![st.message],
            },
            other => AdminError::Unavailable(other.to_string()),
        }
    }

    pub async fn read_keys(&self) -> Result<(Option<String>, Vec<VirtualKey>), AdminError> {
        let api: Api<Secret> = Api::namespaced(self.client.clone(), &self.namespace);
        let Some(sec) = api.get_opt(&self.keys_secret).await.map_err(Self::map_kube_err)? else {
            return Ok((None, Vec::new()));
        };
        let rv = sec.metadata.resource_version.clone();
        let raw = extract_secret_str(&sec, KEYS_DATA_KEY)?;
        let keys: Vec<VirtualKey> = if raw.trim().is_empty() {
            Vec::new()
        } else {
            serde_yaml::from_str(&raw).map_err(|e| AdminError::Unavailable(format!("invalid keys.yaml: {e}")))?
        };
        Ok((rv, keys))
    }

    pub async fn write_keys(&self, if_match: Option<&str>, keys: &[VirtualKey]) -> Result<String, AdminError> {
        let api: Api<Secret> = Api::namespaced(self.client.clone(), &self.namespace);
        let mut sec = api
            .get_opt(&self.keys_secret)
            .await
            .map_err(Self::map_kube_err)?
            .ok_or_else(|| AdminError::NotFound(format!("Secret `{}` not found", self.keys_secret)))?;
        check_if_match(sec.metadata.resource_version.as_deref(), if_match)?;
        let yaml = serde_yaml::to_string(keys).map_err(|e| AdminError::Unavailable(e.to_string()))?;
        sec.string_data = None;
        let mut data = sec.data.unwrap_or_default();
        data.insert(KEYS_DATA_KEY.to_string(), k8s_openapi::ByteString(yaml.into_bytes()));
        sec.data = Some(data);
        let updated = api
            .replace(&self.keys_secret, &PostParams::default(), &sec)
            .await
            .map_err(Self::map_kube_err)?;
        Ok(updated.metadata.resource_version.unwrap_or_default())
    }

    pub async fn read_catalog(&self) -> Result<Vec<ModelSpec>, AdminError> {
        let api: Api<ConfigMap> = Api::namespaced(self.client.clone(), &self.namespace);
        let Some(cm) = api.get_opt(&self.catalog_cm).await.map_err(Self::map_kube_err)? else {
            return Ok(Vec::new());
        };
        let Some(raw) = cm.data.as_ref().and_then(|d| d.get(CATALOG_DATA_KEY)) else {
            return Ok(Vec::new());
        };
        if raw.trim().is_empty() {
            return Ok(Vec::new());
        }
        serde_yaml::from_str(raw).map_err(|e| AdminError::Unavailable(format!("invalid models.yaml: {e}")))
    }

    pub async fn read_virtual_models(&self) -> Result<(Option<String>, Vec<VirtualModel>), AdminError> {
        let api: Api<ConfigMap> = Api::namespaced(self.client.clone(), &self.namespace);
        let Some(cm) = api.get_opt(&self.routing_cm).await.map_err(Self::map_kube_err)? else {
            return Ok((None, Vec::new()));
        };
        let rv = cm.metadata.resource_version.clone();
        let Some(raw) = cm.data.as_ref().and_then(|d| d.get(ROUTING_DATA_KEY)) else {
            return Ok((rv, Vec::new()));
        };
        if raw.trim().is_empty() {
            return Ok((rv, Vec::new()));
        }
        let parsed: VirtualModelsFile = serde_yaml::from_str(raw)
            .map_err(|e| AdminError::Unavailable(format!("invalid virtual_models.yaml: {e}")))?;
        Ok((rv, parsed.virtual_models))
    }

    pub async fn write_virtual_models(
        &self,
        if_match: Option<&str>,
        virtual_models: &[VirtualModel],
    ) -> Result<String, AdminError> {
        let api: Api<ConfigMap> = Api::namespaced(self.client.clone(), &self.namespace);
        let yaml = serde_yaml::to_string(&VirtualModelsFile {
            virtual_models: virtual_models.to_vec(),
        })
        .map_err(|e| AdminError::Unavailable(e.to_string()))?;
        match api.get_opt(&self.routing_cm).await.map_err(Self::map_kube_err)? {
            Some(mut cm) => {
                check_if_match(cm.metadata.resource_version.as_deref(), if_match)?;
                let mut data = cm.data.unwrap_or_default();
                data.insert(ROUTING_DATA_KEY.to_string(), yaml);
                cm.data = Some(data);
                let updated = api
                    .replace(&self.routing_cm, &PostParams::default(), &cm)
                    .await
                    .map_err(Self::map_kube_err)?;
                Ok(updated.metadata.resource_version.unwrap_or_default())
            }
            None => {
                if if_match.is_some() {
                    return Err(AdminError::Conflict(format!(
                        "ConfigMap `{}` does not exist yet",
                        self.routing_cm
                    )));
                }
                let cm = ConfigMap {
                    metadata: kube::api::ObjectMeta {
                        name: Some(self.routing_cm.clone()),
                        namespace: Some(self.namespace.clone()),
                        ..Default::default()
                    },
                    data: Some(BTreeMap::from([(ROUTING_DATA_KEY.to_string(), yaml)])),
                    ..Default::default()
                };
                let created = api
                    .create(&PostParams::default(), &cm)
                    .await
                    .map_err(Self::map_kube_err)?;
                Ok(created.metadata.resource_version.unwrap_or_default())
            }
        }
    }

    pub async fn list_models(&self) -> Result<Vec<NopsyModel>, AdminError> {
        let api: Api<NopsyModel> = Api::namespaced(self.client.clone(), &self.namespace);
        api.list(&ListParams::default())
            .await
            .map(|l| l.items)
            .map_err(Self::map_kube_err)
    }

    pub async fn list_profiles(&self) -> Result<Vec<NopsyProfile>, AdminError> {
        let api: Api<NopsyProfile> = Api::namespaced(self.client.clone(), &self.namespace);
        Ok(api
            .list(&ListParams::default())
            .await
            .map_err(Self::map_kube_err)?
            .items)
    }

    pub async fn get_profile(&self, name: &str) -> Result<NopsyProfile, AdminError> {
        let api: Api<NopsyProfile> = Api::namespaced(self.client.clone(), &self.namespace);
        api.get(name).await.map_err(Self::map_kube_err)
    }

    pub async fn create_profile(&self, profile: &NopsyProfile) -> Result<NopsyProfile, AdminError> {
        let api: Api<NopsyProfile> = Api::namespaced(self.client.clone(), &self.namespace);
        api.create(&PostParams::default(), profile)
            .await
            .map_err(Self::map_kube_err)
    }

    pub async fn delete_profile(&self, name: &str) -> Result<(), AdminError> {
        let api: Api<NopsyProfile> = Api::namespaced(self.client.clone(), &self.namespace);
        api.delete(name, &DeleteParams::default())
            .await
            .map_err(Self::map_kube_err)?;
        Ok(())
    }

    pub async fn annotate_profile(&self, name: &str, key: &str, value: &str) -> Result<(), AdminError> {
        let api: Api<NopsyProfile> = Api::namespaced(self.client.clone(), &self.namespace);
        let patch = serde_json::json!({ "metadata": { "annotations": { key: value } } });
        api.patch(name, &PatchParams::default(), &Patch::Merge(&patch))
            .await
            .map_err(Self::map_kube_err)?;
        Ok(())
    }

    pub async fn pod_ip(&self, name: &str) -> Result<String, AdminError> {
        let api: Api<Pod> = Api::namespaced(self.client.clone(), &self.namespace);
        let pod = api.get(name).await.map_err(Self::map_kube_err)?;
        pod.status
            .and_then(|s| s.pod_ip)
            .filter(|ip| !ip.is_empty())
            .ok_or_else(|| AdminError::Unavailable(format!("pod {name} has no IP")))
    }

    pub async fn get_model(&self, name: &str) -> Result<NopsyModel, AdminError> {
        let api: Api<NopsyModel> = Api::namespaced(self.client.clone(), &self.namespace);
        api.get(name).await.map_err(Self::map_kube_err)
    }

    pub async fn create_model(&self, model: &NopsyModel) -> Result<NopsyModel, AdminError> {
        let api: Api<NopsyModel> = Api::namespaced(self.client.clone(), &self.namespace);
        api.create(&PostParams::default(), model)
            .await
            .map_err(Self::map_kube_err)
    }

    pub async fn replace_model(
        &self,
        name: &str,
        if_match: Option<&str>,
        mut model: NopsyModel,
    ) -> Result<NopsyModel, AdminError> {
        let current = self.get_model(name).await?;
        check_if_match(current.metadata.resource_version.as_deref(), if_match)?;
        model.metadata = current.metadata;
        model.status = current.status;
        let api: Api<NopsyModel> = Api::namespaced(self.client.clone(), &self.namespace);
        api.replace(name, &PostParams::default(), &model)
            .await
            .map_err(Self::map_kube_err)
    }

    pub async fn delete_model(&self, name: &str, if_match: Option<&str>) -> Result<(), AdminError> {
        let current = self.get_model(name).await?;
        check_if_match(current.metadata.resource_version.as_deref(), if_match)?;
        let mut dp = DeleteParams::default();
        if let Some(rv) = current.metadata.resource_version {
            dp.preconditions = Some(kube::api::Preconditions {
                resource_version: Some(rv),
                uid: current.metadata.uid,
            });
        }
        let api: Api<NopsyModel> = Api::namespaced(self.client.clone(), &self.namespace);
        api.delete(name, &dp).await.map_err(Self::map_kube_err)?;
        Ok(())
    }

    pub async fn list_pods_by_label(&self, selector: &str) -> Result<Vec<Pod>, AdminError> {
        let api: Api<Pod> = Api::namespaced(self.client.clone(), &self.namespace);
        api.list(&ListParams::default().labels(selector))
            .await
            .map(|l| l.items)
            .map_err(Self::map_kube_err)
    }

    pub async fn read_placement_cm(&self) -> Result<(Option<String>, BTreeMap<String, String>), AdminError> {
        let api: Api<ConfigMap> = Api::namespaced(self.client.clone(), &self.namespace);
        let Some(cm) = api
            .get_opt(&self.placement_specs_cm)
            .await
            .map_err(Self::map_kube_err)?
        else {
            return Ok((None, BTreeMap::new()));
        };
        Ok((cm.metadata.resource_version, cm.data.unwrap_or_default()))
    }

    pub async fn write_placement_cm_key(
        &self,
        if_match: Option<&str>,
        key: &str,
        value: String,
    ) -> Result<String, AdminError> {
        let api: Api<ConfigMap> = Api::namespaced(self.client.clone(), &self.namespace);
        match api
            .get_opt(&self.placement_specs_cm)
            .await
            .map_err(Self::map_kube_err)?
        {
            Some(mut cm) => {
                check_if_match(cm.metadata.resource_version.as_deref(), if_match)?;
                let mut data = cm.data.unwrap_or_default();
                data.insert(key.to_string(), value);
                cm.data = Some(data);
                let updated = api
                    .replace(&self.placement_specs_cm, &PostParams::default(), &cm)
                    .await
                    .map_err(Self::map_kube_err)?;
                Ok(updated.metadata.resource_version.unwrap_or_default())
            }
            None => {
                if if_match.is_some() {
                    return Err(AdminError::Conflict(format!(
                        "ConfigMap `{}` does not exist yet",
                        self.placement_specs_cm
                    )));
                }
                let cm = ConfigMap {
                    metadata: kube::api::ObjectMeta {
                        name: Some(self.placement_specs_cm.clone()),
                        namespace: Some(self.namespace.clone()),
                        ..Default::default()
                    },
                    data: Some(BTreeMap::from([(key.to_string(), value)])),
                    ..Default::default()
                };
                let created = api
                    .create(&PostParams::default(), &cm)
                    .await
                    .map_err(Self::map_kube_err)?;
                Ok(created.metadata.resource_version.unwrap_or_default())
            }
        }
    }

    pub async fn annotate_model_move(
        &self,
        name: &str,
        if_match: Option<&str>,
        cards: Vec<String>,
    ) -> Result<(String, u64), AdminError> {
        let mut current = self.get_model(name).await?;
        check_if_match(current.metadata.resource_version.as_deref(), if_match)?;
        let status_rev = current
            .status
            .as_ref()
            .and_then(|s| s.placement.as_ref())
            .map_or(0, |p| p.revision);
        let ann_rev = current
            .metadata
            .annotations
            .as_ref()
            .and_then(|a| a.get(nopsy_operator::placement::MOVE_ANNOTATION))
            .and_then(|s| serde_json::from_str::<nopsy_operator::placement::MoveRequest>(s).ok())
            .map_or(0, |m| m.revision);
        let next_rev = status_rev.max(ann_rev) + 1;
        let req = nopsy_operator::placement::MoveRequest {
            revision: next_rev,
            cards,
        };
        let val = serde_json::to_string(&req).map_err(|e| AdminError::Unavailable(e.to_string()))?;
        let mut anns = current.metadata.annotations.unwrap_or_default();
        anns.insert(nopsy_operator::placement::MOVE_ANNOTATION.to_string(), val);
        current.metadata.annotations = Some(anns);
        let api: Api<NopsyModel> = Api::namespaced(self.client.clone(), &self.namespace);
        let updated = api
            .replace(name, &PostParams::default(), &current)
            .await
            .map_err(Self::map_kube_err)?;
        Ok((updated.metadata.resource_version.unwrap_or_default(), next_rev))
    }
}

pub fn check_if_match(actual_rv: Option<&str>, if_match: Option<&str>) -> Result<(), AdminError> {
    if let Some(expected) = if_match {
        let expected = expected.trim().trim_matches('"');
        if actual_rv != Some(expected) {
            return Err(AdminError::Conflict(format!(
                "resourceVersion mismatch: expected `{expected}`, actual `{}`",
                actual_rv.unwrap_or("")
            )));
        }
    }
    Ok(())
}

fn extract_secret_str(sec: &Secret, key: &str) -> Result<String, AdminError> {
    if let Some(s) = sec.string_data.as_ref().and_then(|m| m.get(key)) {
        return Ok(s.clone());
    }
    if let Some(b) = sec.data.as_ref().and_then(|m| m.get(key)) {
        return String::from_utf8(b.0.clone())
            .map_err(|e| AdminError::Unavailable(format!("non-utf8 secret key `{key}`: {e}")));
    }
    Ok(String::new())
}
