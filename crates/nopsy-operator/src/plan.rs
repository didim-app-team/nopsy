//! 조정 단계 결정(순수 함수): 관측된 클러스터 상태 → 적용할 단계 + `status`.
//!
//! ARCHITECTURE §3.10 조정 순서: PVC → Warm-up Job → Deployment 롤아웃 → 카탈로그.

use crate::crd::{Condition, NopsyModelStatus, Phase};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobState {
    Running,
    Succeeded,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeployObs {
    /// Deployment가 롤아웃한 `observedSpecHash`(Pod 템플릿 어노테이션).
    pub spec_hash: Option<String>,
    pub ready_replicas: i32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Observed {
    /// 현재 해시의 Warm-up Job 상태(없으면 `None`).
    pub warmup: Option<JobState>,
    pub deployment: Option<DeployObs>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Claim,
    Pvc,
    Service,
    Warmup,
    Deployment,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub steps: Vec<Step>,
    pub status: NopsyModelStatus,
}

fn status(phase: Phase, hash: &str, obs: &Observed, message: Option<String>) -> NopsyModelStatus {
    let ready = obs.deployment.as_ref().map_or(0, |d| d.ready_replicas);
    let cond = |t: &str, ok: bool, reason: &str| Condition {
        type_: t.into(),
        status: if ok { "True" } else { "False" }.into(),
        reason: Some(reason.into()),
        message: message.clone(),
    };
    let warmed = matches!(obs.warmup, Some(JobState::Succeeded))
        || obs
            .deployment
            .as_ref()
            .is_some_and(|d| d.spec_hash.as_deref() == Some(hash));
    NopsyModelStatus {
        phase,
        ready_replicas: ready,
        // 지금 실제로 서빙 중인 스펙 해시(롤아웃 전에는 이전 값).
        observed_spec_hash: obs.deployment.as_ref().and_then(|d| d.spec_hash.clone()),
        message: message.clone(),
        conditions: vec![
            cond("WarmedUp", warmed, if warmed { "Succeeded" } else { "Pending" }),
            cond("Ready", phase == Phase::Ready, &format!("{phase:?}")),
        ],
    }
}

/// `hash`: 현재 CR 스펙의 `observedSpecHash`, `replicas`: 목표 레플리카.
pub fn plan(hash: &str, replicas: i32, obs: &Observed) -> Plan {
    let mut steps = vec![Step::Claim, Step::Pvc, Step::Service];
    let serving_current = obs
        .deployment
        .as_ref()
        .is_some_and(|d| d.spec_hash.as_deref() == Some(hash));
    if serving_current {
        // 같은 해시: 레플리카 수 등 해시 밖 변경만 반영한다(Warm-up 불필요).
        steps.push(Step::Deployment);
        let ready = obs.deployment.as_ref().map_or(0, |d| d.ready_replicas);
        let phase = if ready >= replicas {
            Phase::Ready
        } else {
            Phase::WarmingUp
        };
        let msg = (phase == Phase::WarmingUp).then(|| format!("rollout: {ready}/{replicas} ready"));
        return Plan {
            steps,
            status: status(phase, hash, obs, msg),
        };
    }
    match &obs.warmup {
        None => {
            steps.push(Step::Warmup);
            Plan {
                steps,
                status: status(Phase::WarmingUp, hash, obs, Some("warm-up job started".into())),
            }
        }
        Some(JobState::Running) => Plan {
            steps,
            status: status(Phase::WarmingUp, hash, obs, Some("warm-up job running".into())),
        },
        Some(JobState::Succeeded) => {
            steps.push(Step::Deployment);
            Plan {
                steps,
                status: status(Phase::WarmingUp, hash, obs, Some("warm-up done; rolling out".into())),
            }
        }
        // 실패: 기존 Deployment는 건드리지 않는다.
        Some(JobState::Failed(why)) => Plan {
            steps,
            status: status(Phase::Degraded, hash, obs, Some(format!("warm-up failed: {why}"))),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: &str = "hashnew";

    fn dep(h: &str, ready: i32) -> Option<DeployObs> {
        Some(DeployObs {
            spec_hash: Some(h.into()),
            ready_replicas: ready,
        })
    }

    fn obs(w: Option<JobState>, d: Option<DeployObs>) -> Observed {
        Observed {
            warmup: w,
            deployment: d,
        }
    }

    #[test]
    fn first_deploy_creates_pvc_then_warmup_and_no_deployment() {
        let p = plan(H, 2, &obs(None, None));
        assert_eq!(p.steps, [Step::Claim, Step::Pvc, Step::Service, Step::Warmup]);
        assert_eq!(p.status.phase, Phase::WarmingUp);
    }

    #[test]
    fn running_warmup_waits_without_touching_deployment() {
        let p = plan(H, 2, &obs(Some(JobState::Running), dep("old", 2)));
        assert!(!p.steps.contains(&Step::Deployment) && !p.steps.contains(&Step::Warmup));
        assert_eq!(p.status.phase, Phase::WarmingUp);
        // 이전 버전이 계속 서빙 중임을 status가 보여준다.
        assert_eq!(p.status.ready_replicas, 2);
        assert_eq!(p.status.observed_spec_hash.as_deref(), Some("old"));
    }

    #[test]
    fn rollout_only_after_warmup_success() {
        let p = plan(H, 2, &obs(Some(JobState::Succeeded), dep("old", 2)));
        assert_eq!(p.steps.last(), Some(&Step::Deployment));
        let warm = p.steps.iter().position(|s| *s == Step::Pvc).unwrap();
        assert!(warm < p.steps.len() - 1, "PVC가 Deployment보다 먼저");
        assert_eq!(p.status.phase, Phase::WarmingUp);
    }

    #[test]
    fn failed_warmup_keeps_existing_deployment_and_reports_degraded() {
        let p = plan(H, 2, &obs(Some(JobState::Failed("OOM".into())), dep("old", 2)));
        assert!(!p.steps.contains(&Step::Deployment));
        assert_eq!(p.status.phase, Phase::Degraded);
        assert!(p.status.message.as_deref().unwrap().contains("OOM"));
        assert_eq!(p.status.ready_replicas, 2, "기존 Deployment 유지");
    }

    #[test]
    fn current_hash_ready_is_ready_and_scaling_applies_deployment() {
        let p = plan(H, 3, &obs(None, dep(H, 3)));
        assert_eq!(p.status.phase, Phase::Ready);
        assert!(p.steps.contains(&Step::Deployment) && !p.steps.contains(&Step::Warmup));
        let p = plan(H, 4, &obs(None, dep(H, 3)));
        assert_eq!(p.status.phase, Phase::WarmingUp, "스케일 아웃 진행 중");
    }

    #[test]
    fn conditions_reflect_phase() {
        let p = plan(H, 1, &obs(None, dep(H, 1)));
        let ready = p.status.conditions.iter().find(|c| c.type_ == "Ready").unwrap();
        assert_eq!(ready.status, "True");
        let p = plan(H, 1, &obs(Some(JobState::Failed("x".into())), None));
        let ready = p.status.conditions.iter().find(|c| c.type_ == "Ready").unwrap();
        assert_eq!(ready.status, "False");
    }
}
