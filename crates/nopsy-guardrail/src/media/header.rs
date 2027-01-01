//! PNG/JPEG/WebP 헤더에서 해상도만 파싱한다(픽셀 디코딩 없음).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageMeta {
    pub mime: &'static str,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderError {
    /// PNG/JPEG/WebP가 아니다.
    Unsupported,
    /// 형식은 맞지만 헤더가 손상·절단되었거나 해상도가 0이다.
    Corrupt,
}

fn be16(b: &[u8], i: usize) -> Option<u32> {
    Some(u16::from_be_bytes([*b.get(i)?, *b.get(i + 1)?]) as u32)
}

fn be32(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_be_bytes([
        *b.get(i)?,
        *b.get(i + 1)?,
        *b.get(i + 2)?,
        *b.get(i + 3)?,
    ]))
}

fn le16(b: &[u8], i: usize) -> Option<u32> {
    Some(u16::from_le_bytes([*b.get(i)?, *b.get(i + 1)?]) as u32)
}

fn le24(b: &[u8], i: usize) -> Option<u32> {
    Some(*b.get(i)? as u32 | (*b.get(i + 1)? as u32) << 8 | (*b.get(i + 2)? as u32) << 16)
}

fn dims_png(b: &[u8]) -> Option<(u32, u32)> {
    if b.get(12..16)? != b"IHDR" {
        return None;
    }
    Some((be32(b, 16)?, be32(b, 20)?))
}

fn dims_jpeg(b: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2;
    loop {
        while *b.get(i)? != 0xFF {
            i += 1;
        }
        while *b.get(i)? == 0xFF {
            i += 1;
        }
        let m = *b.get(i)?;
        i += 1;
        match m {
            0xD8 | 0x01 | 0xD0..=0xD7 => continue,
            0xD9 | 0xDA => return None,
            0xC0..=0xCF if !matches!(m, 0xC4 | 0xC8 | 0xCC) => return Some((be16(b, i + 5)?, be16(b, i + 3)?)),
            _ => i += be16(b, i)? as usize,
        }
    }
}

fn dims_webp(b: &[u8]) -> Option<(u32, u32)> {
    match b.get(12..16)? {
        b"VP8 " => {
            if b.get(23..26)? != [0x9D, 0x01, 0x2A] {
                return None;
            }
            Some((le16(b, 26)? & 0x3FFF, le16(b, 28)? & 0x3FFF))
        }
        b"VP8L" => {
            if *b.get(20)? != 0x2F {
                return None;
            }
            let bits = u32::from_le_bytes([*b.get(21)?, *b.get(22)?, *b.get(23)?, *b.get(24)?]);
            Some(((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1))
        }
        b"VP8X" => Some((le24(b, 24)? + 1, le24(b, 27)? + 1)),
        _ => None,
    }
}

pub fn parse_image_header(b: &[u8]) -> Result<ImageMeta, HeaderError> {
    let (mime, dims) = if b.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        ("image/png", dims_png(b))
    } else if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        ("image/jpeg", dims_jpeg(b))
    } else if b.len() >= 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        ("image/webp", dims_webp(b))
    } else {
        return Err(HeaderError::Unsupported);
    };
    match dims {
        Some((width, height)) if width > 0 && height > 0 => Ok(ImageMeta { mime, width, height }),
        _ => Err(HeaderError::Corrupt),
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    pub fn png(w: u32, h: u32) -> Vec<u8> {
        let mut v = vec![
            0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R',
        ];
        v.extend(w.to_be_bytes());
        v.extend(h.to_be_bytes());
        v.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
        v
    }

    pub fn jpeg(w: u16, h: u16) -> Vec<u8> {
        // SOI + APP0(JFIF) + SOF0
        let mut v = vec![
            0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0, 1, 1, 0, 0, 1, 0, 1, 0, 0,
        ];
        v.extend([0xFF, 0xC0, 0x00, 0x11, 8]);
        v.extend(h.to_be_bytes());
        v.extend(w.to_be_bytes());
        v.extend([3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
        v
    }

    pub fn webp_vp8x(w: u32, h: u32) -> Vec<u8> {
        let mut v = b"RIFF\x1a\x00\x00\x00WEBPVP8X\x0a\x00\x00\x00".to_vec();
        v.extend([0, 0, 0, 0]);
        v.extend(&(w - 1).to_le_bytes()[..3]);
        v.extend(&(h - 1).to_le_bytes()[..3]);
        v
    }

    pub fn webp_vp8l(w: u32, h: u32) -> Vec<u8> {
        let mut v = b"RIFF\x1a\x00\x00\x00WEBPVP8L\x05\x00\x00\x00\x2f".to_vec();
        let bits = (w - 1) | ((h - 1) << 14);
        v.extend(bits.to_le_bytes());
        v
    }

    pub fn webp_vp8(w: u16, h: u16) -> Vec<u8> {
        let mut v = b"RIFF\x1a\x00\x00\x00WEBPVP8 \x0a\x00\x00\x00\x00\x00\x00\x9d\x01\x2a".to_vec();
        v.extend(w.to_le_bytes());
        v.extend(h.to_le_bytes());
        v
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;

    #[test]
    fn parses_png_jpeg_and_all_webp_flavors() {
        let m = |b: Vec<u8>| parse_image_header(&b).unwrap();
        assert_eq!(
            m(png(640, 480)),
            ImageMeta {
                mime: "image/png",
                width: 640,
                height: 480
            }
        );
        assert_eq!(
            m(jpeg(1920, 1080)),
            ImageMeta {
                mime: "image/jpeg",
                width: 1920,
                height: 1080
            }
        );
        assert_eq!(
            m(webp_vp8x(4000, 3000)),
            ImageMeta {
                mime: "image/webp",
                width: 4000,
                height: 3000
            }
        );
        assert_eq!(
            m(webp_vp8l(321, 123)),
            ImageMeta {
                mime: "image/webp",
                width: 321,
                height: 123
            }
        );
        assert_eq!(
            m(webp_vp8(800, 600)),
            ImageMeta {
                mime: "image/webp",
                width: 800,
                height: 600
            }
        );
    }

    #[test]
    fn rejects_other_formats_and_corrupt_headers() {
        assert_eq!(parse_image_header(b"GIF89a....."), Err(HeaderError::Unsupported));
        assert_eq!(parse_image_header(b"<svg></svg>"), Err(HeaderError::Unsupported));
        assert_eq!(parse_image_header(&png(0, 10)), Err(HeaderError::Corrupt));
        assert_eq!(
            parse_image_header(&png(10, 10)[..14]),
            Err(HeaderError::Corrupt),
            "절단"
        );
        assert_eq!(
            parse_image_header(&[0xFF, 0xD8, 0xFF, 0xDA, 0, 2]),
            Err(HeaderError::Corrupt),
            "SOF 없이 SOS"
        );
    }

    #[test]
    fn jpeg_skips_unrelated_segments_before_sof() {
        let mut v = jpeg(10, 20);
        // SOF 앞에 COM 세그먼트 삽입
        let com = [0xFF, 0xFE, 0x00, 0x06, b'a', b'b', b'c', b'd'];
        let at = 20;
        v.splice(at..at, com);
        assert_eq!(parse_image_header(&v).unwrap().height, 20);
    }
}
