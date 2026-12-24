//! 멀티모달 미디어 검증(M3.3): 이미지 `data:` URI·원격 URL 검증, `mm_limits`, SSRF 차단, 오디오 형식.

pub mod audio;
pub mod header;
pub mod ssrf;

use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use nopsy_common::MmLimits;
use serde_json::Value;

use crate::error::ApiError;
use header::{HeaderError, parse_image_header};
use ssrf::{HttpsFetcher, ImageFetcher};

/// 모델에 `mm_limits`가 없을 때 쓰는 보수적 기본값(ARCHITECTURE.md §3.7 예시와 동일).
pub const DEFAULT_LIMITS: MmLimits = MmLimits {
    max_images: 4,
    max_image_bytes: 10_485_760,
    max_pixels: 4_194_304,
};

#[derive(Debug, PartialEq, Eq)]
pub enum MediaError {
    InvalidUrl(String),
    HostNotAllowed(String),
    BlockedAddress(String),
    UnsupportedImageType(String),
    CorruptImage,
    TooManyImages { max: u32 },
    TooLarge { max: u64 },
    TooManyPixels { max: u64 },
    Fetch(String),
    UnsupportedAudio(String),
}

impl From<MediaError> for ApiError {
    fn from(e: MediaError) -> Self {
        use MediaError::*;
        match e {
            HostNotAllowed(m) => {
                ApiError::forbidden_code("image_host_not_allowed", format!("image URL not allowed: {m}"))
            }
            BlockedAddress(m) => ApiError::forbidden_code(
                "image_address_blocked",
                format!("image host resolves to a blocked address: {m}"),
            ),
            InvalidUrl(m) => ApiError::bad_request("invalid_image_url", m),
            UnsupportedImageType(m) => ApiError::bad_request("unsupported_image_type", m),
            CorruptImage => ApiError::bad_request("invalid_image", "image header is corrupt or truncated"),
            TooManyImages { max } => {
                ApiError::bad_request("too_many_images", format!("at most {max} images per request"))
            }
            TooLarge { max } => ApiError::bad_request("image_too_large", format!("image exceeds {max} bytes")),
            TooManyPixels { max } => {
                ApiError::bad_request("image_resolution_too_large", format!("image exceeds {max} pixels"))
            }
            Fetch(m) => ApiError::bad_request("image_fetch_failed", m),
            UnsupportedAudio(m) => ApiError::bad_request("unsupported_audio", m),
        }
    }
}

pub struct MediaPolicy {
    /// `https` 원격 이미지를 허용하는 정확히 일치하는 호스트(소문자).
    pub allowed_image_hosts: Vec<String>,
    pub fetcher: Arc<dyn ImageFetcher>,
}

impl Default for MediaPolicy {
    fn default() -> Self {
        Self {
            allowed_image_hosts: Vec::new(),
            fetcher: Arc::new(HttpsFetcher::default()),
        }
    }
}

impl MediaPolicy {
    pub fn with_hosts(hosts: impl IntoIterator<Item = String>) -> Self {
        Self {
            allowed_image_hosts: hosts.into_iter().map(|h| h.to_ascii_lowercase()).collect(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageInfo {
    pub width: u32,
    pub height: u32,
}

impl ImageInfo {
    /// ARCHITECTURE.md §3.9: `ceil(w*h / 784)`.
    pub fn tokens(self) -> u64 {
        (self.width as u64 * self.height as u64).div_ceil(784)
    }
}

/// 본문에서 `image_url`의 URL 문자열을 모두 모은다(`{"image_url":{"url":..}}` 또는 `{"image_url":".."}`).
fn collect_urls<'a>(v: &'a mut Value, out: &mut Vec<&'a mut String>) {
    match v {
        Value::Array(a) => a.iter_mut().for_each(|c| collect_urls(c, out)),
        Value::Object(m) => {
            for (k, c) in m.iter_mut() {
                if k == "image_url" {
                    match c {
                        Value::String(s) => out.push(s),
                        Value::Object(o) => {
                            if let Some(Value::String(s)) = o.get_mut("url") {
                                out.push(s);
                            }
                        }
                        _ => {}
                    }
                } else {
                    collect_urls(c, out);
                }
            }
        }
        _ => {}
    }
}

fn check_image(bytes: &[u8], limits: &MmLimits) -> Result<(ImageInfo, &'static str), MediaError> {
    if bytes.len() as u64 > limits.max_image_bytes {
        return Err(MediaError::TooLarge {
            max: limits.max_image_bytes,
        });
    }
    let meta = parse_image_header(bytes).map_err(|e| match e {
        HeaderError::Unsupported => MediaError::UnsupportedImageType("only png, jpeg and webp are supported".into()),
        HeaderError::Corrupt => MediaError::CorruptImage,
    })?;
    if meta.width as u64 * meta.height as u64 > limits.max_pixels {
        return Err(MediaError::TooManyPixels { max: limits.max_pixels });
    }
    Ok((
        ImageInfo {
            width: meta.width,
            height: meta.height,
        },
        meta.mime,
    ))
}

/// 디코딩·헤더 파싱은 CPU 작업이므로 블로킹 풀에서 실행한다.
async fn validate_data_uri(uri: String, limits: MmLimits) -> Result<ImageInfo, MediaError> {
    tokio::task::spawn_blocking(move || {
        let rest = uri
            .strip_prefix("data:")
            .ok_or_else(|| MediaError::InvalidUrl("not a data URI".into()))?;
        let (meta, payload) = rest
            .split_once(',')
            .ok_or_else(|| MediaError::InvalidUrl("malformed data URI".into()))?;
        let mime = meta
            .strip_suffix(";base64")
            .ok_or_else(|| MediaError::InvalidUrl("data URI must be base64".into()))?
            .to_ascii_lowercase();
        if !["image/png", "image/jpeg", "image/webp"].contains(&mime.as_str()) {
            return Err(MediaError::UnsupportedImageType(format!("`{mime}`")));
        }
        if (payload.len() as u64 / 4) * 3 > limits.max_image_bytes + 3 {
            return Err(MediaError::TooLarge {
                max: limits.max_image_bytes,
            });
        }
        let bytes = STANDARD
            .decode(payload.trim())
            .map_err(|_| MediaError::InvalidUrl("invalid base64".into()))?;
        let (info, detected) = check_image(&bytes, &limits)?;
        if detected != mime {
            return Err(MediaError::UnsupportedImageType(format!(
                "declared `{mime}` but content is `{detected}`"
            )));
        }
        Ok(info)
    })
    .await
    .map_err(|e| MediaError::Fetch(e.to_string()))?
}

async fn fetch_and_inline(
    policy: &MediaPolicy,
    raw: &str,
    limits: MmLimits,
) -> Result<(String, ImageInfo), MediaError> {
    let url: reqwest::Url = raw.parse().map_err(|_| MediaError::InvalidUrl("invalid URL".into()))?;
    if url.scheme() != "https" {
        return Err(MediaError::HostNotAllowed(format!(
            "scheme `{}` (https only)",
            url.scheme()
        )));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(MediaError::HostNotAllowed("credentials in URL".into()));
    }
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    if !policy.allowed_image_hosts.contains(&host) {
        return Err(MediaError::HostNotAllowed(format!(
            "host `{host}` is not in allowed_image_hosts"
        )));
    }
    let bytes = policy.fetcher.fetch(&url, limits.max_image_bytes).await?;
    tokio::task::spawn_blocking(move || {
        let (info, mime) = check_image(&bytes, &limits)?;
        Ok((format!("data:{mime};base64,{}", STANDARD.encode(&bytes)), info))
    })
    .await
    .map_err(|e| MediaError::Fetch(e.to_string()))?
}

/// 요청 본문의 모든 이미지를 검사하고 원격 URL은 `data:` URI로 치환한다. 이미지 개수는 어떤 다운로드보다 먼저 검사한다.
pub async fn validate_images(
    policy: &MediaPolicy,
    limits: &MmLimits,
    body: &mut Value,
) -> Result<Vec<ImageInfo>, MediaError> {
    let mut urls = Vec::new();
    collect_urls(body, &mut urls);
    if urls.len() as u32 > limits.max_images {
        return Err(MediaError::TooManyImages { max: limits.max_images });
    }
    let mut infos = Vec::with_capacity(urls.len());
    for url in urls {
        if url.starts_with("data:") {
            infos.push(validate_data_uri(url.clone(), *limits).await?);
        } else {
            let (inlined, info) = fetch_and_inline(policy, url, *limits).await?;
            *url = inlined;
            infos.push(info);
        }
    }
    Ok(infos)
}

#[cfg(test)]
mod tests {
    use super::header::fixtures::*;
    use super::ssrf::ImageFetcher;
    use super::*;
    use async_trait::async_trait;
    use serde_json::json;
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeFetcher {
        body: Vec<u8>,
        calls: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl ImageFetcher for FakeFetcher {
        async fn fetch(&self, url: &reqwest::Url, _max: u64) -> Result<Vec<u8>, MediaError> {
            self.calls.lock().unwrap().push(url.to_string());
            Ok(self.body.clone())
        }
    }

    fn policy(body: Vec<u8>, hosts: &[&str]) -> (MediaPolicy, Arc<FakeFetcher>) {
        let f = Arc::new(FakeFetcher {
            body,
            ..Default::default()
        });
        let p = MediaPolicy {
            allowed_image_hosts: hosts.iter().map(|s| s.to_string()).collect(),
            fetcher: f.clone(),
        };
        (p, f)
    }

    fn data_uri(mime: &str, bytes: &[u8]) -> String {
        format!("data:{mime};base64,{}", STANDARD.encode(bytes))
    }

    fn msg(urls: &[String]) -> Value {
        let parts: Vec<Value> = urls
            .iter()
            .map(|u| json!({"type":"image_url","image_url":{"url":u}}))
            .collect();
        json!({"messages":[{"role":"user","content": parts}]})
    }

    const L: MmLimits = MmLimits {
        max_images: 2,
        max_image_bytes: 4096,
        max_pixels: 1_000_000,
    };

    #[tokio::test]
    async fn valid_data_uris_pass_and_report_resolution() {
        let (p, _) = policy(vec![], &[]);
        let mut b = msg(&[
            data_uri("image/png", &png(640, 480)),
            data_uri("image/jpeg", &jpeg(100, 50)),
        ]);
        let infos = validate_images(&p, &L, &mut b).await.unwrap();
        assert_eq!(
            infos,
            vec![
                ImageInfo {
                    width: 640,
                    height: 480
                },
                ImageInfo { width: 100, height: 50 }
            ]
        );
        assert_eq!(infos[0].tokens(), (640u64 * 480).div_ceil(784));
    }

    #[tokio::test]
    async fn limits_are_enforced_with_distinct_errors() {
        let (p, f) = policy(vec![], &["img.example.com"]);
        let ok = data_uri("image/png", &png(10, 10));
        // 개수 초과: 다운로드 이전에 거절
        let mut b = msg(&[ok.clone(), ok.clone(), "https://img.example.com/x.png".into()]);
        assert_eq!(
            validate_images(&p, &L, &mut b).await,
            Err(MediaError::TooManyImages { max: 2 })
        );
        assert!(f.calls.lock().unwrap().is_empty());
        // 해상도 초과
        let mut b = msg(&[data_uri("image/png", &png(2000, 2000))]);
        assert_eq!(
            validate_images(&p, &L, &mut b).await,
            Err(MediaError::TooManyPixels { max: 1_000_000 })
        );
        // 바이트 초과
        let mut big = png(10, 10);
        big.extend(vec![0u8; 5000]);
        let mut b = msg(&[data_uri("image/png", &big)]);
        assert_eq!(
            validate_images(&p, &L, &mut b).await,
            Err(MediaError::TooLarge { max: 4096 })
        );
        // 형식·선언 불일치·손상
        let mut b = msg(&[data_uri("image/gif", b"GIF89a")]);
        assert!(matches!(
            validate_images(&p, &L, &mut b).await,
            Err(MediaError::UnsupportedImageType(_))
        ));
        let mut b = msg(&[data_uri("image/png", &jpeg(10, 10))]);
        assert!(matches!(
            validate_images(&p, &L, &mut b).await,
            Err(MediaError::UnsupportedImageType(_))
        ));
        let mut b = msg(&[data_uri("image/png", &png(10, 10)[..14])]);
        assert_eq!(validate_images(&p, &L, &mut b).await, Err(MediaError::CorruptImage));
        let mut b = msg(&["data:image/png;base64,@@@@".into()]);
        assert!(matches!(
            validate_images(&p, &L, &mut b).await,
            Err(MediaError::InvalidUrl(_))
        ));
    }

    #[tokio::test]
    async fn remote_urls_need_https_allowlist_and_are_inlined() {
        let (p, f) = policy(webp_vp8x(320, 200), &["img.example.com"]);
        for bad in [
            "http://img.example.com/a.webp",
            "https://evil.example.com/a.webp",
            "https://img.example.com.evil.com/a.webp",
            "https://user:pw@img.example.com/a.webp",
            "https://169.254.169.254/latest/meta-data",
            "file:///etc/passwd",
            "ftp://img.example.com/a.png",
        ] {
            let mut b = msg(&[bad.to_string()]);
            let e = validate_images(&p, &L, &mut b).await.unwrap_err();
            assert!(
                matches!(e, MediaError::HostNotAllowed(_) | MediaError::InvalidUrl(_)),
                "{bad}: {e:?}"
            );
        }
        assert!(
            f.calls.lock().unwrap().is_empty(),
            "허용되지 않은 URL은 연결 시도조차 하지 않는다"
        );

        let mut b = msg(&["https://IMG.example.com/a.webp".into()]);
        let infos = validate_images(&p, &L, &mut b).await.unwrap();
        assert_eq!(
            infos,
            vec![ImageInfo {
                width: 320,
                height: 200
            }]
        );
        let inlined = b["messages"][0]["content"][0]["image_url"]["url"].as_str().unwrap();
        assert!(inlined.starts_with("data:image/webp;base64,"), "{inlined}");
        assert_eq!(f.calls.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn remote_content_is_validated_like_inline_images() {
        let (p, _) = policy(png(5000, 5000), &["img.example.com"]);
        let mut b = msg(&["https://img.example.com/huge.png".into()]);
        assert!(matches!(
            validate_images(&p, &L, &mut b).await,
            Err(MediaError::TooManyPixels { .. })
        ));
        let (p, _) = policy(b"<html>not an image</html>".to_vec(), &["img.example.com"]);
        let mut b = msg(&["https://img.example.com/x.png".into()]);
        assert!(matches!(
            validate_images(&p, &L, &mut b).await,
            Err(MediaError::UnsupportedImageType(_))
        ));
    }

    #[tokio::test]
    async fn string_form_image_url_and_text_only_bodies() {
        let (p, _) = policy(vec![], &[]);
        let mut b = json!({"messages":[{"role":"user","content":[{"type":"image_url","image_url": data_uri("image/png", &png(8, 8))}]}]});
        assert_eq!(validate_images(&p, &L, &mut b).await.unwrap().len(), 1);
        let mut t = json!({"messages":[{"role":"user","content":"hi"}]});
        assert!(validate_images(&p, &L, &mut t).await.unwrap().is_empty());
    }
}
