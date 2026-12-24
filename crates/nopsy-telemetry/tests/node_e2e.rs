//! Mock RSMD(gRPC/TCP) + Mock Kubelet PodResources(gRPC/UDS) + Mock vLLM(HTTP)로 노드 전체 경로를 검증한다.

use std::collections::{BTreeMap, HashMap};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nopsy_common::{NpuEndpointHealthSnapshot, RoutingState};
use nopsy_proto::podresources as pr;
use nopsy_proto::rblnservices as pb;
use nopsy_telemetry::collector::{Collector, CollectorConfig, LABEL_MODEL, LABEL_PORT};
use nopsy_telemetry::exporter::Exporter;
use nopsy_telemetry::podres::{DEFAULT_RESOURCE_NAME, KubeletPodResources};
use nopsy_telemetry::pods::{PodMeta, StaticPodMeta};
use nopsy_telemetry::rsmd::RsmdSource;
use nopsy_telemetry::vllm::HttpVllmSource;
use tokio::net::{TcpListener, UnixListener};
use tokio_stream::{
    Stream, StreamExt,
    wrappers::{TcpListenerStream, UnixListenerStream},
};
use tonic::{Request, Response, Status};

type BoxStream<T> = Pin<Box<dyn Stream<Item = Result<T, Status>> + Send>>;

#[derive(Clone)]
struct MockDevice {
    name: String,
    uuid: String,
    serviceable: bool,
    temperature: f32,
    events: Vec<pb::EventSource>,
}

#[derive(Clone, Default)]
struct MockRsmd(Arc<Mutex<Vec<MockDevice>>>);

fn unimpl<T>() -> Result<Response<T>, Status> {
    Err(Status::unimplemented("mock"))
}

#[tonic::async_trait]
impl pb::rbln_services_server::RblnServices for MockRsmd {
    type getDeviceListStream = BoxStream<pb::Device>;
    type getServiceableDeviceListStream = BoxStream<pb::Device>;
    type getEventInfoStream = BoxStream<pb::EventInfo>;
    type getTotalInfoStream = BoxStream<pb::DeviceInfo>;

    async fn get_device_list(&self, _: Request<pb::Empty>) -> Result<Response<Self::getDeviceListStream>, Status> {
        unimpl()
    }
    async fn get_serviceable_device_list(
        &self,
        _: Request<pb::Empty>,
    ) -> Result<Response<Self::getServiceableDeviceListStream>, Status> {
        let v: Vec<_> = self
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|d| d.serviceable)
            .map(|d| {
                Ok(pb::Device {
                    name: d.name.clone(),
                    dev_id: "1250".into(),
                    uuid: d.uuid.clone(),
                })
            })
            .collect();
        Ok(Response::new(Box::pin(tokio_stream::iter(v))))
    }
    async fn reset_device(&self, _: Request<pb::Device>) -> Result<Response<pb::StatusMsg>, Status> {
        unimpl()
    }
    async fn reset_all_device(&self, _: Request<pb::Empty>) -> Result<Response<pb::StatusMsg>, Status> {
        unimpl()
    }
    async fn get_version(&self, _: Request<pb::Device>) -> Result<Response<pb::VersionInfo>, Status> {
        unimpl()
    }
    async fn get_hw_info(&self, _: Request<pb::Device>) -> Result<Response<pb::HwInfo>, Status> {
        unimpl()
    }
    async fn get_memory_info(&self, _: Request<pb::Device>) -> Result<Response<pb::MemoryInfo>, Status> {
        unimpl()
    }
    async fn get_clock_info(&self, _: Request<pb::Device>) -> Result<Response<pb::ClockInfo>, Status> {
        unimpl()
    }
    async fn get_event_info(&self, req: Request<pb::Device>) -> Result<Response<Self::getEventInfoStream>, Status> {
        let name = req.into_inner().name;
        let events: Vec<_> = self
            .0
            .lock()
            .unwrap()
            .iter()
            .find(|d| d.name == name)
            .map(|d| d.events.clone())
            .unwrap_or_default()
            .into_iter()
            .map(|e| {
                Ok(pb::EventInfo {
                    dev_name: name.clone(),
                    event_type: 0,
                    value: e as i32,
                    sub_value: 0,
                    kernel_time: 1.0,
                    utc_time: String::new(),
                })
            })
            .collect();
        // 이벤트를 보낸 뒤 스트림은 열어 둔다.
        Ok(Response::new(Box::pin(
            tokio_stream::iter(events).chain(tokio_stream::pending()),
        )))
    }
    async fn get_total_info(&self, _: Request<pb::Empty>) -> Result<Response<Self::getTotalInfoStream>, Status> {
        let v: Vec<_> = self
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|d| d.serviceable)
            .map(|d| {
                Ok(pb::DeviceInfo {
                    name: d.name.clone(),
                    uuid: d.uuid.clone(),
                    total_mem: 16.0,
                    used_mem: 4.0,
                    temperature: d.temperature,
                    watt: 120.0,
                    fw_version: String::new(),
                    drv_version: String::new(),
                    utilization: 30.0,
                    err_status: 0,
                })
            })
            .collect();
        Ok(Response::new(Box::pin(tokio_stream::iter(v))))
    }
    async fn get_utilization(&self, _: Request<pb::Device>) -> Result<Response<pb::UtilInfo>, Status> {
        unimpl()
    }
}

struct MockPodRes(pr::ListPodResourcesResponse);

#[tonic::async_trait]
impl pr::pod_resources_lister_server::PodResourcesLister for MockPodRes {
    async fn list(
        &self,
        _: Request<pr::ListPodResourcesRequest>,
    ) -> Result<Response<pr::ListPodResourcesResponse>, Status> {
        Ok(Response::new(self.0.clone()))
    }
}

fn dev(name: &str) -> MockDevice {
    MockDevice {
        name: name.into(),
        uuid: format!("uuid-{name}"),
        serviceable: true,
        temperature: 60.0,
        events: vec![],
    }
}

fn pod_resources(pod: &str, ids: &[&str]) -> pr::PodResources {
    pr::PodResources {
        name: pod.into(),
        namespace: "nopsy".into(),
        containers: vec![pr::ContainerResources {
            name: "vllm".into(),
            devices: vec![pr::ContainerDevices {
                resource_name: DEFAULT_RESOURCE_NAME.into(),
                device_ids: ids.iter().map(|s| s.to_string()).collect(),
            }],
            dynamic_resources: vec![],
        }],
    }
}

struct Node {
    collector: Collector,
    rsmd: MockRsmd,
    _dir: tempfile::TempDir,
}

async fn start_node() -> Node {
    // Mock RSMD (TCP)
    let rsmd = MockRsmd(Arc::new(Mutex::new((0..4).map(|i| dev(&format!("rbln{i}"))).collect())));
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let rsmd_addr = l.local_addr().unwrap();
    let svc = pb::rbln_services_server::RblnServicesServer::new(rsmd.clone());
    tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(svc)
            .serve_with_incoming(TcpListenerStream::new(l)),
    );

    // Mock Kubelet PodResources (UDS)
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("kubelet.sock");
    let ul = UnixListener::bind(&sock).unwrap();
    let resp = pr::ListPodResourcesResponse {
        pod_resources: vec![
            pod_resources("pod-a", &["rbln0", "rbln1"]),
            pod_resources("pod-b", &["uuid-rbln2", "uuid-rbln3"]),
        ],
    };
    let svc = pr::pod_resources_lister_server::PodResourcesListerServer::new(MockPodRes(resp));
    tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(svc)
            .serve_with_incoming(UnixListenerStream::new(ul)),
    );

    // Mock vLLM /metrics
    let app = axum::Router::new().route(
        "/metrics",
        axum::routing::get(|| async {
            "vllm:num_requests_waiting{model_name=\"m\"} 1.0\nvllm:kv_cache_usage_perc{model_name=\"m\"} 0.25\n"
        }),
    );
    let vl = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let vllm_port = vl.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(vl, app).await.unwrap() });

    let pod = |name: &str| PodMeta {
        namespace: "nopsy".into(),
        name: name.into(),
        ip: "127.0.0.1".into(),
        ready: true,
        labels: BTreeMap::from([
            (LABEL_MODEL.to_string(), "exaone".to_string()),
            (LABEL_PORT.to_string(), vllm_port.to_string()),
        ]),
    };
    let collector = Collector::new(
        CollectorConfig::new("node-1"),
        Arc::new(RsmdSource::new(&format!("http://{rsmd_addr}")).unwrap()),
        Arc::new(KubeletPodResources::connect_uds(&sock, DEFAULT_RESOURCE_NAME).unwrap()),
        Arc::new(StaticPodMeta(vec![pod("pod-a"), pod("pod-b")])),
        Arc::new(HttpVllmSource::new()),
    );
    Node {
        collector,
        rsmd,
        _dir: dir,
    }
}

async fn collect_until(
    c: &mut Collector,
    pred: impl Fn(&[NpuEndpointHealthSnapshot]) -> bool,
) -> Vec<NpuEndpointHealthSnapshot> {
    for _ in 0..40 {
        let s = c.collect().await.unwrap();
        if pred(&s) {
            return s;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("condition not reached");
}

fn states(s: &[NpuEndpointHealthSnapshot]) -> HashMap<&str, RoutingState> {
    s.iter().map(|e| (e.endpoint_id.as_str(), e.routing_state)).collect()
}

#[tokio::test]
async fn healthy_node_maps_cards_to_pods() {
    let mut n = start_node().await;
    let s = n.collector.collect().await.unwrap();
    assert_eq!(
        states(&s),
        HashMap::from([("pod-a", RoutingState::Healthy), ("pod-b", RoutingState::Healthy)])
    );
    assert_eq!(
        s[0].allocated_devices
            .iter()
            .map(|d| d.name.as_str())
            .collect::<Vec<_>>(),
        ["rbln0", "rbln1"]
    );
    assert_eq!(
        s[1].allocated_devices
            .iter()
            .map(|d| d.name.as_str())
            .collect::<Vec<_>>(),
        ["rbln2", "rbln3"],
        "uuid 할당도 매칭"
    );
    assert_eq!(s[0].vllm_queue_waiting, 1);
    assert!((s[0].vllm_kv_cache_usage_pct - 25.0).abs() < 0.01);
    assert_eq!(s[0].allocated_devices[0].memory_total_bytes, 16 * 1024 * 1024 * 1024);
}

#[tokio::test]
async fn card_fault_event_opens_only_pod_holding_that_card() {
    let mut n = start_node().await;
    n.rsmd.0.lock().unwrap()[1].events = vec![pb::EventSource::TdrEvent];
    let s = collect_until(&mut n.collector, |s| states(s)["pod-a"] == RoutingState::CircuitOpen).await;
    assert_eq!(states(&s)["pod-b"], RoutingState::Healthy);

    let ex = Exporter::new();
    ex.update(&s);
    let text = ex.render();
    assert!(
        text.contains(r#"nopsy_endpoint_routing_state{endpoint_id="pod-a",model="exaone",state="CIRCUIT_OPEN"} 1"#),
        "{text}"
    );
    assert!(text.contains(r#"nopsy_endpoint_routing_state{endpoint_id="pod-b",model="exaone",state="HEALTHY"} 1"#));
    assert!(text.contains("rbln_npu_up{"));
}

#[tokio::test]
async fn card_dropping_from_serviceable_list_opens_its_pod_only() {
    let mut n = start_node().await;
    assert_eq!(
        states(&n.collector.collect().await.unwrap())["pod-b"],
        RoutingState::Healthy
    );
    n.rsmd.0.lock().unwrap()[2].serviceable = false;
    let s = n.collector.collect().await.unwrap();
    assert_eq!(
        states(&s),
        HashMap::from([("pod-a", RoutingState::Healthy), ("pod-b", RoutingState::CircuitOpen)])
    );
}

#[tokio::test]
async fn thermal_throttling_degrades_only_owning_pod() {
    let mut n = start_node().await;
    n.rsmd.0.lock().unwrap()[3].temperature = 92.0;
    let s = n.collector.collect().await.unwrap();
    assert_eq!(
        states(&s),
        HashMap::from([("pod-a", RoutingState::Healthy), ("pod-b", RoutingState::Degraded)])
    );
    assert_eq!(s[1].weight_multiplier, 0.25);
}
