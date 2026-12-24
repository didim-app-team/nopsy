//! STT 업로드 파일 검증: 허용 확장자 + 매직바이트(ARCHITECTURE.md §3.9).

use super::MediaError;

fn has_magic(ext: &str, b: &[u8]) -> bool {
    match ext {
        "wav" => b.len() >= 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WAVE",
        "mp3" => b.starts_with(b"ID3") || (b.len() >= 2 && b[0] == 0xFF && b[1] & 0xE0 == 0xE0),
        "flac" => b.starts_with(b"fLaC"),
        "m4a" => b.len() >= 12 && &b[4..8] == b"ftyp",
        "ogg" => b.starts_with(b"OggS"),
        "webm" => b.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]),
        _ => false,
    }
}

pub fn validate_audio(filename: &str, head: &[u8]) -> Result<(), MediaError> {
    let ext = filename
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    if !["wav", "mp3", "flac", "m4a", "ogg", "webm"].contains(&ext.as_str()) {
        return Err(MediaError::UnsupportedAudio(format!("extension `{ext}`")));
    }
    if !has_magic(&ext, head) {
        return Err(MediaError::UnsupportedAudio(format!(
            "content does not look like .{ext}"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_matching_extension_and_magic() {
        assert!(validate_audio("a.WAV", b"RIFF\0\0\0\0WAVEfmt ").is_ok());
        assert!(validate_audio("a.mp3", b"ID3\x04").is_ok());
        assert!(validate_audio("a.mp3", &[0xFF, 0xFB, 0x90]).is_ok());
        assert!(validate_audio("a.flac", b"fLaC\0").is_ok());
        assert!(validate_audio("a.m4a", b"\0\0\0\x20ftypM4A ").is_ok());
        assert!(validate_audio("a.ogg", b"OggS\0").is_ok());
        assert!(validate_audio("a.webm", &[0x1A, 0x45, 0xDF, 0xA3, 0]).is_ok());
    }

    #[test]
    fn rejects_unknown_extension_and_mismatched_content() {
        assert!(validate_audio("a.exe", b"MZ").is_err());
        assert!(validate_audio("noext", b"RIFF\0\0\0\0WAVE").is_err());
        assert!(validate_audio("a.wav", b"<html>").is_err());
        assert!(
            validate_audio("a.mp3", b"RIFF\0\0\0\0WAVE").is_err(),
            "확장자와 내용 불일치"
        );
    }
}
