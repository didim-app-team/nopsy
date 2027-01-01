//! 스트림 Hold-back 텍스트 필터. 입력(가명화)과 출력(복원·마스킹·차단)이 같은 엔진을 쓴다.

use std::collections::BTreeSet;
use std::sync::Arc;

use nopsy_common::{FilterChunk, TextFilter};

use super::patterns::Kind;
use super::scanner::Scanner;
use super::vault::Vault;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// PII → Vault 토큰, 시크릿 → 차단.
    Input,
    /// Vault 토큰 → 원문 복원, 그 외 PII → 마스킹, 시크릿 → 차단.
    Output,
}

/// 가시 효과 없이 탐지를 우회하거나 프롬프트를 숨기는 데 쓰이는 문자(제로폭·방향 제어·태그 문자 등).
pub fn is_invisible(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{180E}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}'
        | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}' | '\u{E0000}'..='\u{E007F}')
}

pub struct ScanFilter {
    scanner: Arc<Scanner>,
    vault: Arc<Vault>,
    mode: Mode,
    /// `false`면 Vault 가명화·복원을 하지 않고 남은 PII를 차단한다.
    vault_roundtrip: bool,
    buf: String,
    /// `buf` 앞에서 이미 소비한 마지막 문자(경계 규칙용).
    prev: Option<char>,
    blocked: bool,
    triggered: BTreeSet<&'static str>,
}

impl ScanFilter {
    pub fn new(scanner: Arc<Scanner>, vault: Arc<Vault>, mode: Mode) -> Self {
        Self::with_vault_roundtrip(scanner, vault, mode, true)
    }

    pub fn with_vault_roundtrip(scanner: Arc<Scanner>, vault: Arc<Vault>, mode: Mode, vault_roundtrip: bool) -> Self {
        Self {
            scanner,
            vault,
            mode,
            vault_roundtrip,
            buf: String::new(),
            prev: None,
            blocked: false,
            triggered: BTreeSet::new(),
        }
    }

    /// 지금까지 감지된 스캐너 이름(원문 없음).
    pub fn triggered(&self) -> &BTreeSet<&'static str> {
        &self.triggered
    }

    fn drain(&mut self, fin: bool) -> FilterChunk {
        let mut out = FilterChunk {
            blocked: self.blocked,
            ..FilterChunk::default()
        };
        if self.blocked {
            return out;
        }
        let mut pos = 0;
        let mut hold: Option<usize> = None;
        while let Some(hit) = self.scanner.find(&self.buf, pos, self.prev) {
            if !fin && self.scanner.is_live(&self.buf[hit.start..]) {
                // 이후 입력으로 더 길어지거나 다른 패턴이 될 수 있다(경계 문자 확인 포함) → 이 시작점부터 보류.
                hold = Some(hit.start);
                break;
            }
            out.text.push_str(&self.buf[pos..hit.start]);
            let def = self.scanner.def(hit.def);
            let raw = &self.buf[hit.start..hit.end];
            match (def.kind, self.mode) {
                (Kind::Secret, _) => {
                    self.triggered.insert(def.name);
                    self.blocked = true;
                    out.blocked = true;
                    self.buf.clear();
                    return out;
                }
                (Kind::Pii, _) if !self.vault_roundtrip => {
                    self.triggered.insert(def.name);
                    self.blocked = true;
                    out.blocked = true;
                    self.buf.clear();
                    return out;
                }
                (Kind::Pii, Mode::Input) => {
                    out.text.push_str(&self.vault.tokenize(def.entity, raw));
                    out.redacted = true;
                    self.triggered.insert(def.name);
                }
                (Kind::Pii, Mode::Output) => {
                    out.text.push_str(&format!("[REDACTED:{}]", def.entity));
                    out.redacted = true;
                    self.triggered.insert(def.name);
                }
                (Kind::Token, Mode::Output) if !self.vault_roundtrip => out.text.push_str(raw),
                (Kind::Token, Mode::Output) => match self.vault.restore(raw) {
                    Some(original) => out.text.push_str(&original),
                    None => out.text.push_str(raw),
                },
                (Kind::Token, Mode::Input) => out.text.push_str(raw),
            }
            pos = hit.end;
        }
        let cut = if fin {
            self.buf.len()
        } else {
            let live = self.scanner.live_tail_start(&self.buf[pos..]).map(|i| pos + i);
            match (hold, live) {
                (Some(a), Some(b)) => a.min(b),
                (a, b) => a.or(b).unwrap_or(self.buf.len()),
            }
        };
        out.text.push_str(&self.buf[pos..cut]);
        if let Some(c) = self.buf[..cut].chars().next_back() {
            self.prev = Some(c);
        }
        self.buf.drain(..cut);
        out
    }
}

impl TextFilter for ScanFilter {
    fn feed(&mut self, delta: &str) -> FilterChunk {
        let before = self.buf.len();
        self.buf.extend(delta.chars().filter(|c| !is_invisible(*c)));
        let stripped = self.buf.len() - before != delta.len();
        let mut out = self.drain(false);
        out.redacted |= stripped;
        out
    }

    fn finish(&mut self) -> FilterChunk {
        self.drain(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scanner() -> Arc<Scanner> {
        static S: std::sync::OnceLock<Arc<Scanner>> = std::sync::OnceLock::new();
        S.get_or_init(|| Arc::new(Scanner::new())).clone()
    }

    fn run(mode: Mode, vault: &Arc<Vault>, chunks: &[&str]) -> (String, bool, bool) {
        let mut f = ScanFilter::new(scanner(), vault.clone(), mode);
        let (mut text, mut blocked, mut redacted) = (String::new(), false, false);
        for c in chunks {
            let o = f.feed(c);
            text.push_str(&o.text);
            blocked |= o.blocked;
            redacted |= o.redacted;
        }
        let o = f.finish();
        text.push_str(&o.text);
        (text, blocked | o.blocked, redacted | o.redacted)
    }

    fn vault() -> Arc<Vault> {
        Arc::new(Vault::new())
    }

    #[test]
    fn input_pii_becomes_deterministic_tokens() {
        let v = vault();
        let (t, blocked, redacted) = run(Mode::Input, &v, &["메일 a@b.com, 전화 010-1234-5678, 다시 a@b.com"]);
        assert!(!blocked && redacted);
        assert!(!t.contains("a@b.com") && !t.contains("010-1234"));
        assert_eq!(t.matches("[[PII:EMAIL:").count(), 2);
        let tokens: Vec<&str> = t.match_indices("[[PII:EMAIL:").map(|(i, _)| &t[i..i + 26]).collect();
        assert_eq!(tokens[0], tokens[1], "같은 값은 같은 토큰");
        assert_eq!(v.len(), 2);
    }

    #[test]
    fn output_restores_tokens_and_masks_unknown_pii() {
        let v = vault();
        let tok = v.tokenize("EMAIL", "a@b.com");
        let (t, blocked, redacted) = run(Mode::Output, &v, &[&format!("보낼 곳: {tok}. 참고 x@y.org")]);
        assert!(!blocked && redacted);
        assert_eq!(t, "보낼 곳: a@b.com. 참고 [REDACTED:EMAIL]");
    }

    #[test]
    fn secrets_block_in_both_modes() {
        for mode in [Mode::Input, Mode::Output] {
            let (_, blocked, _) = run(mode, &vault(), &["키는 sk-abcdefghijklmnopqrstuvwxyz0123 입니다"]);
            assert!(blocked);
        }
    }

    #[test]
    fn invisible_chars_are_stripped_so_split_secrets_are_caught() {
        let (t, blocked, redacted) = run(Mode::Output, &vault(), &["hi\u{200b} there\u{e0041}"]);
        assert_eq!(t, "hi there");
        assert!(!blocked && redacted);
        let (_, blocked, _) = run(Mode::Output, &vault(), &["sk-\u{200b}abcdefghijklmnopqrstuvwxyz0123 "]);
        assert!(blocked);
    }

    #[test]
    fn plain_text_passes_through_unchanged_and_fully_flushed() {
        let (t, blocked, redacted) = run(
            Mode::Output,
            &vault(),
            &["안녕하세요, ", "이것은 ", "일반 텍스트입니다 1234"],
        );
        assert_eq!(t, "안녕하세요, 이것은 일반 텍스트입니다 1234");
        assert!(!blocked && !redacted);
    }

    #[test]
    fn pii_split_across_chunks_is_still_masked_and_nothing_leaks_early() {
        let v = vault();
        let mut f = ScanFilter::new(scanner(), v, Mode::Output);
        let mut emitted = String::new();
        for c in ["연락처 010-12", "34-56", "78 입니다"] {
            let o = f.feed(c);
            assert!(!o.text.contains("010-12"), "접두사 누출: {:?}", o.text);
            emitted.push_str(&o.text);
        }
        emitted.push_str(&f.finish().text);
        assert_eq!(emitted, "연락처 [REDACTED:KR_PHONE] 입니다");
    }

    #[test]
    fn token_split_across_chunks_is_restored() {
        let v = vault();
        let tok = v.tokenize("KR_PHONE", "010-1234-5678");
        let (a, b) = tok.split_at(9);
        let (t, ..) = run(Mode::Output, &v, &["번호는 ", a, b, " 입니다"]);
        assert_eq!(t, "번호는 010-1234-5678 입니다");
    }

    #[test]
    fn boundary_aware_across_chunks() {
        // 14자리 숫자열의 일부는 RRN이 아니다 — 청크가 갈라져도 같은 결과여야 한다.
        let (t, blocked, redacted) = run(Mode::Output, &vault(), &["99010112", "34568", "9"]);
        assert_eq!(t, "99010112345689");
        assert!(!blocked && !redacted);
    }

    /// 청크 경계가 어디든 결과가 한 번에 처리한 것과 같아야 한다(UTF-8 경계 포함, 누출·오탐 없음).
    #[test]
    fn chunking_is_invariant_for_every_split_and_pseudo_random_splits() {
        let corpus = [
            "연락처 010-1234-5678 또는 a.b@ex-ample.co.kr, 카드 4111 1111 1111 1111 끝.",
            "주민 900101-1234568 / SSN 123-45-6789 / IBAN GB82 WEST 1234 5698 7654 32 입니다.",
            "99010112345689 는 번호가 아니고 4111 1111 1111 1112 도 카드가 아니다. 😀 이모지와 한글.",
            "토큰 [[PII:EMAIL:0123456789ab]] 은 모르는 토큰이라 그대로 남는다. user@host.io!",
            "sk-abcdefghijklmnopqrstuvwxyz0123 뒤에 오는 텍스트",
            "아무 민감정보 없는 긴 문장입니다 hello world 12 34 56 78",
        ];
        for mode in [Mode::Input, Mode::Output] {
            for text in corpus {
                let v = vault();
                let whole = run(mode, &v, &[text]);
                let bounds: Vec<usize> = text.char_indices().map(|(i, _)| i).chain([text.len()]).collect();
                for &b in &bounds {
                    assert_eq!(
                        run(mode, &v, &[&text[..b], &text[b..]]),
                        whole,
                        "split@{b} {mode:?} {text}"
                    );
                }
                let mut seed = 0x9e37_79b9_u64;
                for _ in 0..200 {
                    let (mut chunks, mut last) = (Vec::new(), 0);
                    for &b in &bounds[1..] {
                        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                        if (seed >> 33).is_multiple_of(4) {
                            chunks.push(&text[last..b]);
                            last = b;
                        }
                    }
                    chunks.push(&text[last..]);
                    assert_eq!(run(mode, &v, &chunks), whole, "{chunks:?} {mode:?}");
                }
            }
        }
    }
}
