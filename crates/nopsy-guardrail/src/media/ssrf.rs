//! SSRF 방어: 차단 대역 판정, 해석 결과 검증, DNS 리바인딩 방지(검증한 IP로 연결 고정), 리다이렉트 비추종.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use super::MediaError;
#[cfg(feature = "media")]
use std::io;
#[cfg(feature = "media")]
use std::net::SocketAddr;
#[cfg(feature = "media")]
use std::sync::Arc;
#[cfg(feature = "media")]
use std::time::Duration;

#[cfg(feature = "media")]
use async_trait::async_trait;
#[cfg(feature = "media")]
use futures::StreamExt;

/// 루프백·사설·링크로컬(클라우드 메타데이터 `169.254.169.254` 포함)·CGNAT·멀티캐스트·예약·문서용 대역.
pub fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => blocked_v4(v4),
        IpAddr::V6(v6) => blocked_v6(v6),
    }
}

fn blocked_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || o[0] == 0
        || o[0] >= 240
        || (o[0] == 100 && (64..128).contains(&o[1]))
        || (o[0] == 192 && o[1] == 0 && (o[2] == 0 || o[2] == 2))
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
        || (o[0] == 198 && o[1] == 51 && o[2] == 100)
        || (o[0] == 203 && o[1] == 0 && o[2] == 113)
}

fn embedded_v4(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    let s = ip.segments();
    // IPv4-mapped ::ffff:a.b.c.d, NAT64 64:ff9b::/96, 6to4 2002::/16
    if s[..5] == [0, 0, 0, 0, 0] && s[5] == 0xFFFF {
        return ip.to_ipv4_mapped();
    }
    if s[0] == 0x64 && s[1] == 0xFF9B && s[2..6] == [0, 0, 0, 0] {
        return Some(Ipv4Addr::new(
            (s[6] >> 8) as u8,
            s[6] as u8,
            (s[7] >> 8) as u8,
            s[7] as u8,
        ));
    }
    if s[0] == 0x2002 {
        return Some(Ipv4Addr::new(
            (s[1] >> 8) as u8,
            s[1] as u8,
            (s[2] >> 8) as u8,
            s[2] as u8,
        ));
    }
    None
}

fn blocked_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = embedded_v4(ip) {
        return blocked_v4(v4);
    }
    let s = ip.segments();
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (s[0] & 0xFE00) == 0xFC00 // fc00::/7 unique local
        || (s[0] & 0xFFC0) == 0xFE80 // fe80::/10 link-local
        || (s[0] == 0x2001 && s[1] == 0x0DB8) // documentation
}

#[cfg(feature = "media")]
#[async_trait]
pub trait Resolve: Send + Sync {
    async fn lookup(&self, host: &str, port: u16) -> io::Result<Vec<IpAddr>>;
}

#[cfg(feature = "media")]
pub struct SystemResolver;

#[cfg(feature = "media")]
#[async_trait]
impl Resolve for SystemResolver {
    async fn lookup(&self, host: &str, port: u16) -> io::Result<Vec<IpAddr>> {
        Ok(tokio::net::lookup_host((host, port)).await?.map(|a| a.ip()).collect())
    }
}

#[cfg(feature = "media")]
#[async_trait]
pub trait ImageFetcher: Send + Sync {
    /// 허용 목록·스킴 검사를 통과한 URL의 본문을 최대 `max_bytes`까지 가져온다.
    async fn fetch(&self, url: &reqwest::Url, max_bytes: u64) -> Result<Vec<u8>, MediaError>;
}

#[cfg(feature = "media")]
pub struct HttpsFetcher {
    resolver: Arc<dyn Resolve>,
    timeout: Duration,
    /// 테스트 전용: 평문 HTTP·루프백 허용.
    #[cfg(test)]
    pub(crate) allow_plain_loopback: bool,
}

#[cfg(feature = "media")]
impl Default for HttpsFetcher {
    fn default() -> Self {
        Self::new(Arc::new(SystemResolver))
    }
}

#[cfg(feature = "media")]
impl HttpsFetcher {
    pub fn new(resolver: Arc<dyn Resolve>) -> Self {
        Self {
            resolver,
            timeout: Duration::from_secs(10),
            #[cfg(test)]
            allow_plain_loopback: false,
        }
    }
}

#[cfg(feature = "media")]
fn blocked(host: &str, ip: IpAddr) -> MediaError {
    MediaError::BlockedAddress(format!("{host} → {ip}"))
}

#[cfg(feature = "media")]
#[async_trait]
impl ImageFetcher for HttpsFetcher {
    async fn fetch(&self, url: &reqwest::Url, max_bytes: u64) -> Result<Vec<u8>, MediaError> {
        let host = url
            .host_str()
            .ok_or_else(|| MediaError::HostNotAllowed("no host".into()))?;
        let port = url.port_or_known_default().unwrap_or(443);
        #[cfg(test)]
        let permissive = self.allow_plain_loopback;
        #[cfg(not(test))]
        let permissive = false;
        if url.scheme() != "https" && !permissive {
            return Err(MediaError::HostNotAllowed(format!("scheme {}", url.scheme())));
        }
        let ips = match host.parse::<IpAddr>() {
            Ok(ip) => vec![ip],
            Err(_) => self
                .resolver
                .lookup(host, port)
                .await
                .map_err(|e| MediaError::Fetch(format!("dns {host}: {e}")))?,
        };
        if ips.is_empty() {
            return Err(MediaError::Fetch(format!("dns {host}: no address")));
        }
        // 하나라도 차단 대역이면 거절(혼합 응답을 이용한 리바인딩 방지).
        if !permissive && let Some(ip) = ips.iter().find(|ip| is_blocked_ip(**ip)) {
            return Err(blocked(host, *ip));
        }
        // 검증한 주소로 연결을 고정해 요청 시점의 재해석(DNS 리바인딩)을 막는다.
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(self.timeout)
            .resolve(host, SocketAddr::new(ips[0], port))
            .build()
            .map_err(|e| MediaError::Fetch(e.to_string()))?;
        let resp = client
            .get(url.clone())
            .send()
            .await
            .map_err(|e| MediaError::Fetch(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(MediaError::Fetch(format!("status {}", resp.status())));
        }
        if resp.content_length().is_some_and(|n| n > max_bytes) {
            return Err(MediaError::TooLarge { max: max_bytes });
        }
        let mut buf = Vec::new();
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| MediaError::Fetch(e.to_string()))?;
            if (buf.len() + chunk.len()) as u64 > max_bytes {
                return Err(MediaError::TooLarge { max: max_bytes });
            }
            buf.extend_from_slice(&chunk);
        }
        Ok(buf)
    }
}

#[cfg(all(test, feature = "media"))]
mod tests {
    use super::*;
    use axum::Router;
    use axum::response::Redirect;
    use axum::routing::get;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn blocks_private_loopback_linklocal_metadata_and_embedded_v4() {
        for s in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.0.10",
            "169.254.169.254",
            "0.0.0.0",
            "100.64.0.1",
            "224.0.0.1",
            "255.255.255.255",
            "192.0.2.1",
            "198.18.0.1",
            "240.0.0.1",
            "::1",
            "::",
            "fc00::1",
            "fd12:3456::1",
            "fe80::1",
            "ff02::1",
            "2001:db8::1",
            "::ffff:169.254.169.254",
            "::ffff:10.0.0.1",
            "64:ff9b::7f00:1",
            "2002:7f00:1::1",
        ] {
            assert!(is_blocked_ip(ip(s)), "{s} 는 차단되어야 한다");
        }
        for s in [
            "8.8.8.8",
            "1.1.1.1",
            "172.32.0.1",
            "100.63.0.1",
            "2606:4700:4700::1111",
            "::ffff:8.8.8.8",
        ] {
            assert!(!is_blocked_ip(ip(s)), "{s} 는 허용되어야 한다");
        }
    }

    struct Fixed(Vec<IpAddr>);
    #[async_trait]
    impl Resolve for Fixed {
        async fn lookup(&self, _: &str, _: u16) -> io::Result<Vec<IpAddr>> {
            Ok(self.0.clone())
        }
    }

    fn fetcher(ips: &[&str]) -> HttpsFetcher {
        HttpsFetcher::new(Arc::new(Fixed(ips.iter().map(|s| ip(s)).collect())))
    }

    fn url(s: &str) -> reqwest::Url {
        s.parse().unwrap()
    }

    #[tokio::test]
    async fn rejects_non_https_and_blocked_resolutions_before_connecting() {
        let f = fetcher(&["93.184.216.34"]);
        assert!(matches!(
            f.fetch(&url("http://img.example.com/a.png"), 10).await,
            Err(MediaError::HostNotAllowed(_))
        ));
        for ips in [
            vec!["10.0.0.5"],
            vec!["169.254.169.254"],
            vec!["127.0.0.1"],
            vec!["93.184.216.34", "10.0.0.5"],
        ] {
            let f = fetcher(&ips);
            assert!(
                matches!(
                    f.fetch(&url("https://img.example.com/a.png"), 10).await,
                    Err(MediaError::BlockedAddress(_))
                ),
                "{ips:?}"
            );
        }
        // IP 리터럴 호스트도 같은 검사를 받는다.
        let f = fetcher(&[]);
        assert!(matches!(
            f.fetch(&url("https://169.254.169.254/latest/meta-data"), 10).await,
            Err(MediaError::BlockedAddress(_))
        ));
    }

    async fn serve(app: Router) -> SocketAddr {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let a = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        a
    }

    fn plain(ips: &[&str]) -> HttpsFetcher {
        let mut f = fetcher(ips);
        f.allow_plain_loopback = true;
        f
    }

    #[tokio::test]
    async fn pins_resolution_follows_no_redirects_and_enforces_size() {
        let app = Router::new()
            .route("/ok", get(|| async { vec![7u8; 100] }))
            .route("/big", get(|| async { vec![7u8; 5000] }))
            .route(
                "/redir",
                get(|| async { Redirect::temporary("http://169.254.169.254/latest") }),
            );
        let addr = serve(app).await;
        // 이름은 존재하지 않는 호스트지만 검증된 주소(127.0.0.1)로 고정되어 연결된다.
        let base = format!("http://img.internal.test:{}", addr.port());
        let f = plain(&["127.0.0.1"]);
        assert_eq!(f.fetch(&url(&format!("{base}/ok")), 1000).await.unwrap().len(), 100);
        assert!(matches!(
            f.fetch(&url(&format!("{base}/big")), 1000).await,
            Err(MediaError::TooLarge { max: 1000 })
        ));
        assert!(
            matches!(
                f.fetch(&url(&format!("{base}/redir")), 1000).await,
                Err(MediaError::Fetch(_))
            ),
            "리다이렉트 비추종"
        );
        assert!(matches!(
            f.fetch(&url(&format!("{base}/missing")), 1000).await,
            Err(MediaError::Fetch(_))
        ));
    }
}
