//! RSMD(RBLN Service Management Daemon) gRPC 클라이언트.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use nopsy_common::DeviceStatus;
use nopsy_proto::rblnservices as pb;
use pb::rbln_services_client::RblnServicesClient;
use tonic::transport::{Channel, Endpoint};

use crate::now_ms;

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
/// 이벤트 버퍼 보관 기간. 판정 창(30s)보다 길게 둔다.
const EVENT_RETENTION_MS: u64 = 60_000;

#[derive(Debug, Clone, PartialEq)]
pub struct DeviceReading {
    pub name: String,
    pub uuid: String,
    pub dev_id: String,
    pub status: DeviceStatus,
    pub temperature_c: f32,
    pub power_watt: f32,
    pub mem_used_bytes: u64,
    pub mem_total_bytes: u64,
    pub utilization_pct: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeviceEvent {
    pub device: String,
    /// `TDR_EVENT`, `CP_EVENT`, `RSD_HARD_RESET`, `SIGNLE_HARD_RESET`.
    pub kind: String,
    /// 수신 시각(호스트 시계).
    pub at_unix_ms: u64,
}

#[derive(Debug, Clone, Default)]
pub struct NodeReading {
    pub devices: Vec<DeviceReading>,
    pub events: Vec<DeviceEvent>,
}

#[async_trait]
pub trait DeviceSource: Send + Sync {
    async fn poll(&self) -> anyhow::Result<NodeReading>;
}

#[derive(Clone)]
struct Known {
    uuid: String,
    dev_id: String,
}

pub struct RsmdSource {
    client: RblnServicesClient<Channel>,
    known: Mutex<HashMap<String, Known>>,
    subscribed: Mutex<HashSet<String>>,
    events: Arc<Mutex<Vec<DeviceEvent>>>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl RsmdSource {
    /// tokio 런타임 안에서 호출한다. 연결은 첫 요청 때 맺는다.
    pub fn new(endpoint: &str) -> anyhow::Result<Self> {
        let channel = Endpoint::from_shared(endpoint.to_string())?
            .connect_timeout(Duration::from_secs(2))
            .connect_lazy();
        Ok(Self {
            client: RblnServicesClient::new(channel),
            known: Mutex::default(),
            subscribed: Mutex::default(),
            events: Arc::default(),
            tasks: Mutex::default(),
        })
    }

    fn subscribe(&self, device: pb::Device) {
        if !self.subscribed.lock().unwrap().insert(device.name.clone()) {
            return;
        }
        let client = self.client.clone();
        let events = self.events.clone();
        let handle = tokio::spawn(async move {
            loop {
                match client.clone().get_event_info(device.clone()).await {
                    Ok(resp) => {
                        let mut stream = resp.into_inner();
                        while let Ok(Some(ev)) = stream.message().await {
                            let kind = pb::EventSource::try_from(ev.value)
                                .map(|s| s.as_str_name().to_string())
                                .unwrap_or_else(|_| format!("UNKNOWN_{}", ev.value));
                            events.lock().unwrap().push(DeviceEvent {
                                device: device.name.clone(),
                                kind,
                                at_unix_ms: now_ms(),
                            });
                        }
                    }
                    Err(e) => tracing::warn!(device = %device.name, error = %e, "RSMD event subscribe failed"),
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        });
        self.tasks.lock().unwrap().push(handle);
    }
}

impl Drop for RsmdSource {
    fn drop(&mut self) {
        for t in self.tasks.lock().unwrap().iter() {
            t.abort();
        }
    }
}

async fn drain<T>(mut s: tonic::Streaming<T>) -> Result<Vec<T>, tonic::Status> {
    let mut v = Vec::new();
    while let Some(m) = s.message().await? {
        v.push(m);
    }
    Ok(v)
}

#[async_trait]
impl DeviceSource for RsmdSource {
    async fn poll(&self) -> anyhow::Result<NodeReading> {
        let mut c = self.client.clone();
        let list = drain(c.get_serviceable_device_list(pb::Empty {}).await?.into_inner()).await?;
        let infos = drain(c.get_total_info(pb::Empty {}).await?.into_inner()).await?;

        for d in &list {
            self.known.lock().unwrap().insert(
                d.name.clone(),
                Known {
                    uuid: d.uuid.clone(),
                    dev_id: d.dev_id.clone(),
                },
            );
            self.subscribe(d.clone());
        }
        let listed: HashSet<&str> = list.iter().map(|d| d.name.as_str()).collect();
        let known = self.known.lock().unwrap().clone();

        let mut names: Vec<&String> = known.keys().collect();
        names.sort();
        let devices = names
            .into_iter()
            .map(|name| {
                let k = &known[name];
                let mut r = DeviceReading {
                    name: name.clone(),
                    uuid: k.uuid.clone(),
                    dev_id: k.dev_id.clone(),
                    status: DeviceStatus::NotFound,
                    temperature_c: 0.0,
                    power_watt: 0.0,
                    mem_used_bytes: 0,
                    mem_total_bytes: 0,
                    utilization_pct: 0.0,
                };
                if !listed.contains(name.as_str()) {
                    return r;
                }
                match infos.iter().find(|i| &i.name == name) {
                    Some(i) if i.err_status == pb::Status::Succeed as i32 => {
                        r.temperature_c = i.temperature;
                        r.power_watt = i.watt;
                        r.mem_used_bytes = (i.used_mem as f64 * GIB) as u64;
                        r.mem_total_bytes = (i.total_mem as f64 * GIB) as u64;
                        r.utilization_pct = i.utilization;
                        r.status = if i.utilization > 0.0 {
                            DeviceStatus::Busy
                        } else {
                            DeviceStatus::Ready
                        };
                    }
                    _ => r.status = DeviceStatus::Fault,
                }
                r
            })
            .collect();

        let cutoff = now_ms().saturating_sub(EVENT_RETENTION_MS);
        let mut buf = self.events.lock().unwrap();
        buf.retain(|e| e.at_unix_ms >= cutoff);
        Ok(NodeReading {
            devices,
            events: buf.clone(),
        })
    }
}
