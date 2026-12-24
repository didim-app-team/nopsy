//! Valkey → `HealthTable` 동기화: 주기 스냅샷 읽기(2s)와 긴급 서킷 Pub/Sub 구독.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use nopsy_common::{CIRCUIT_CHANNEL, CircuitEvent, HEALTH_KEY_PREFIX, NpuEndpointHealthSnapshot};
use redis::aio::ConnectionManager;
use tokio::task::JoinHandle;

use crate::health::HealthTable;

pub const SYNC_INTERVAL: Duration = Duration::from_secs(2);

/// `nopsy:health:endpoint:*`를 모두 읽어 테이블을 교체한다. 파싱 불가 항목은 건너뛴다.
pub async fn sync_once(conn: &mut ConnectionManager, table: &HealthTable) -> redis::RedisResult<usize> {
    let pattern = format!("{HEALTH_KEY_PREFIX}*");
    let mut keys: Vec<String> = Vec::new();
    let mut cursor: u64 = 0;
    loop {
        let (next, batch): (u64, Vec<String>) = redis::cmd("SCAN")
            .arg(cursor)
            .arg("MATCH")
            .arg(&pattern)
            .arg("COUNT")
            .arg(200)
            .query_async(conn)
            .await?;
        keys.extend(batch);
        cursor = next;
        if cursor == 0 {
            break;
        }
    }
    let values: Vec<Option<String>> = if keys.is_empty() {
        Vec::new()
    } else {
        redis::cmd("MGET").arg(&keys).query_async(conn).await?
    };
    let snaps: Vec<NpuEndpointHealthSnapshot> = values
        .into_iter()
        .flatten()
        .filter_map(|v| {
            serde_json::from_str(&v)
                .map_err(|e| tracing::warn!(error = %e, "invalid health snapshot"))
                .ok()
        })
        .collect();
    let n = snaps.len();
    table.replace_snapshots(snaps);
    Ok(n)
}

async fn subscribe_loop(client: redis::Client, table: Arc<HealthTable>) {
    loop {
        match client.get_async_pubsub().await {
            Ok(mut ps) => {
                if let Err(e) = ps.subscribe(CIRCUIT_CHANNEL).await {
                    tracing::warn!(error = %e, "circuit channel subscribe failed");
                } else {
                    let mut stream = ps.on_message();
                    while let Some(msg) = stream.next().await {
                        match msg
                            .get_payload::<String>()
                            .ok()
                            .and_then(|p| serde_json::from_str::<CircuitEvent>(&p).ok())
                        {
                            Some(ev) => table.apply_circuit_event(ev),
                            None => tracing::warn!("invalid circuit event"),
                        }
                    }
                }
            }
            Err(e) => tracing::warn!(error = %e, "circuit pubsub connect failed"),
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// 백그라운드 동기화를 시작한다. 반환된 핸들은 프로세스 수명 동안 유지한다.
pub async fn spawn(url: &str, table: Arc<HealthTable>) -> redis::RedisResult<Vec<JoinHandle<()>>> {
    let client = redis::Client::open(url)?;
    let mut conn = ConnectionManager::new(client.clone()).await?;
    let t = table.clone();
    let poll = tokio::spawn(async move {
        loop {
            if let Err(e) = sync_once(&mut conn, &t).await {
                tracing::warn!(error = %e, "health snapshot sync failed");
            }
            tokio::time::sleep(SYNC_INTERVAL).await;
        }
    });
    let sub = tokio::spawn(subscribe_loop(client, table));
    Ok(vec![poll, sub])
}
