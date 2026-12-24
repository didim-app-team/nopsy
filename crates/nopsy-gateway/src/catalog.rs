use nopsy_common::{CanonicalRequest, ModelRouter, ModelSpec, Resolution, RouteError};

/// 실제 모델 카탈로그만 해석하는 `ModelRouter` (가상 모델은 M2.3).
pub struct CatalogRouter {
    models: Vec<ModelSpec>,
}

impl CatalogRouter {
    pub fn new(models: Vec<ModelSpec>) -> Self {
        Self { models }
    }
}

impl ModelRouter for CatalogRouter {
    fn resolve(&self, req: &CanonicalRequest, _estimated_input_tokens: u64) -> Result<Resolution, RouteError> {
        let spec = self
            .models
            .iter()
            .find(|m| m.name == req.model)
            .ok_or_else(|| RouteError::UnknownModel(req.model.clone()))?;
        if spec.task != req.task {
            return Err(RouteError::TaskMismatch {
                endpoint: req.task,
                model: spec.task,
            });
        }
        if let Some(m) = req.input_modalities.iter().find(|m| !spec.supports_modality(**m)) {
            return Err(RouteError::UnsupportedModality(*m));
        }
        Ok(Resolution {
            candidates: vec![spec.clone()],
            route_rule: None,
        })
    }

    fn catalog(&self) -> Vec<ModelSpec> {
        self.models.clone()
    }
}
