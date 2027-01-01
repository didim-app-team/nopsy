//! 시크릿·PII 패턴 표와 검증기. 정규식은 모두 ASCII 고정 길이 상한이 있어 DFA Hold-back 창이 유한하다.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// 일방향 차단(입력·출력 모두 `BLOCKED`).
    Secret,
    /// 입력은 Vault 가명화, 출력은 마스킹.
    Pii,
    /// 출력에서 원문으로 복원하는 Vault 토큰.
    Token,
}

/// 일치 앞뒤 문자에 대한 경계 규칙: 이 부류의 문자가 이웃하면 일치로 보지 않는다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Boundary {
    None,
    Digit,
    Alnum,
}

pub struct PatternDef {
    /// 감사 로그용 스캐너 이름.
    pub name: &'static str,
    /// 토큰·마스크에 쓰는 엔티티 타입(`KR_RRN` 등). 시크릿은 빈 문자열.
    pub entity: &'static str,
    pub regex: &'static str,
    pub kind: Kind,
    pub boundary: Boundary,
    pub validate: fn(&str) -> bool,
}

fn always(_: &str) -> bool {
    true
}

fn digits(s: &str) -> Vec<u32> {
    s.bytes()
        .filter(u8::is_ascii_digit)
        .map(|b| (b - b'0') as u32)
        .collect()
}

pub fn luhn(s: &str) -> bool {
    let d = digits(s);
    if !(13..=19).contains(&d.len()) {
        return false;
    }
    let sum: u32 = d
        .iter()
        .rev()
        .enumerate()
        .map(|(i, &x)| {
            if i % 2 == 1 {
                let y = x * 2;
                if y > 9 { y - 9 } else { y }
            } else {
                x
            }
        })
        .sum();
    sum.is_multiple_of(10)
}

/// 주민등록번호: 생년월일·성별 자리 검증 + (체크섬 일치 또는 하이픈 형식). 2020-10 이후 발급분은 체크섬이 없다.
pub fn kr_rrn(s: &str) -> bool {
    let d = digits(s);
    if d.len() != 13 {
        return false;
    }
    let (mm, dd) = (d[2] * 10 + d[3], d[4] * 10 + d[5]);
    if !(1..=12).contains(&mm) || !(1..=31).contains(&dd) || !(1..=8).contains(&d[6]) {
        return false;
    }
    const W: [u32; 12] = [2, 3, 4, 5, 6, 7, 8, 9, 2, 3, 4, 5];
    let sum: u32 = d.iter().zip(W).map(|(x, w)| x * w).sum();
    let checksum_ok = (11 - sum % 11) % 10 == d[12];
    checksum_ok || s.contains('-')
}

pub fn us_ssn(s: &str) -> bool {
    let d = digits(s);
    if d.len() != 9 {
        return false;
    }
    let area = d[0] * 100 + d[1] * 10 + d[2];
    let group = d[3] * 10 + d[4];
    let serial = d[5] * 1000 + d[6] * 100 + d[7] * 10 + d[8];
    area != 0 && area != 666 && area < 900 && group != 0 && serial != 0
}

pub fn iban(s: &str) -> bool {
    let c: Vec<char> = s.chars().filter(|c| !c.is_whitespace()).collect();
    if !(15..=34).contains(&c.len()) {
        return false;
    }
    let rearranged = c[4..].iter().chain(c[..4].iter());
    let mut rem: u32 = 0;
    for ch in rearranged {
        let v = match ch {
            '0'..='9' => ch.to_digit(10).unwrap(),
            'A'..='Z' => *ch as u32 - 'A' as u32 + 10,
            _ => return false,
        };
        rem = if v >= 10 {
            (rem * 100 + v) % 97
        } else {
            (rem * 10 + v) % 97
        };
    }
    rem == 1
}

macro_rules! def {
    ($name:expr, $entity:expr, $re:expr, $kind:expr, $b:expr, $v:expr) => {
        PatternDef {
            name: $name,
            entity: $entity,
            regex: $re,
            kind: $kind,
            boundary: $b,
            validate: $v,
        }
    };
}

/// 우선순위 순서. 같은 시작 위치에서는 앞선 패턴이 이긴다.
pub const PATTERNS: &[PatternDef] = &[
    def!(
        "secret_openai",
        "",
        r"sk-[A-Za-z0-9_-]{20,100}",
        Kind::Secret,
        Boundary::None,
        always
    ),
    def!(
        "secret_aws",
        "",
        r"AKIA[0-9A-Z]{16}",
        Kind::Secret,
        Boundary::None,
        always
    ),
    def!(
        "secret_github",
        "",
        r"gh[pousr]_[A-Za-z0-9]{36}",
        Kind::Secret,
        Boundary::None,
        always
    ),
    def!(
        "secret_github",
        "",
        r"github_pat_[A-Za-z0-9_]{22,90}",
        Kind::Secret,
        Boundary::None,
        always
    ),
    def!(
        "secret_slack",
        "",
        r"xox[abprs]-[A-Za-z0-9-]{10,100}",
        Kind::Secret,
        Boundary::None,
        always
    ),
    def!(
        "secret_google",
        "",
        r"AIza[0-9A-Za-z_-]{35}",
        Kind::Secret,
        Boundary::None,
        always
    ),
    def!(
        "secret_private_key",
        "",
        r"-----BEGIN (?:[A-Z]{2,10} ){0,3}PRIVATE KEY(?: BLOCK)?-----",
        Kind::Secret,
        Boundary::None,
        always
    ),
    def!(
        "secret_nopsy_key",
        "",
        r"nopsy_vk_[A-Za-z0-9_]{8,100}",
        Kind::Secret,
        Boundary::None,
        always
    ),
    def!(
        "pii_kr_rrn",
        "KR_RRN",
        r"[0-9]{6}-?[1-8][0-9]{6}",
        Kind::Pii,
        Boundary::Digit,
        kr_rrn
    ),
    def!(
        "pii_kr_phone",
        "KR_PHONE",
        r"(?:(?:\+82[ -]?1[016789]|01[016789])[ -]?[0-9]{3,4}[ -]?[0-9]{4}|0(?:2|[3-6][1-5])[ -]?[0-9]{3,4}[ -]?[0-9]{4})",
        Kind::Pii,
        Boundary::Digit,
        always
    ),
    def!(
        "pii_card",
        "CARD",
        r"[0-9](?:[ -]?[0-9]){12,18}",
        Kind::Pii,
        Boundary::Digit,
        luhn
    ),
    def!(
        "pii_us_ssn",
        "US_SSN",
        r"[0-9]{3}-[0-9]{2}-[0-9]{4}",
        Kind::Pii,
        Boundary::Digit,
        us_ssn
    ),
    def!(
        "pii_iban",
        "IBAN",
        r"[A-Z]{2}[0-9]{2}(?: ?[A-Z0-9]{4}){2,7}(?: ?[A-Z0-9]{1,3})?",
        Kind::Pii,
        Boundary::Alnum,
        iban
    ),
    def!(
        "pii_email",
        "EMAIL",
        r"[A-Za-z0-9._%+-]{1,64}@[A-Za-z0-9-]{1,30}(?:\.[A-Za-z0-9-]{1,30}){1,3}",
        Kind::Pii,
        Boundary::None,
        always
    ),
    def!(
        "vault_token",
        "",
        r"\[\[PII:[A-Z_]{2,12}:[0-9a-f]{12}\]\]",
        Kind::Token,
        Boundary::None,
        always
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn luhn_accepts_valid_cards_only() {
        assert!(luhn("4111 1111 1111 1111"));
        assert!(luhn("5500-0000-0000-0004"));
        assert!(!luhn("4111 1111 1111 1112"));
        assert!(!luhn("1234 5678"), "자리 수 부족");
    }

    #[test]
    fn rrn_checks_date_gender_and_checksum_or_hyphen() {
        assert!(kr_rrn("900101-1234568"), "체크섬 일치");
        assert!(kr_rrn("9001011234568"), "하이픈 없이 체크섬 일치");
        assert!(
            kr_rrn("900101-1234567"),
            "하이픈 형식 + 날짜 유효(2020년 이후 발급분 대응)"
        );
        assert!(!kr_rrn("9001011234567"), "하이픈 없고 체크섬 불일치");
        assert!(!kr_rrn("901301-1234568"), "13월");
        assert!(!kr_rrn("900101-9234568"), "성별 자리 9");
        assert!(!kr_rrn("900100-1234568"), "0일");
    }

    #[test]
    fn ssn_and_iban() {
        assert!(us_ssn("123-45-6789"));
        assert!(!us_ssn("000-45-6789"));
        assert!(!us_ssn("666-45-6789"));
        assert!(!us_ssn("900-45-6789"));
        assert!(!us_ssn("123-00-6789"));
        assert!(iban("GB82 WEST 1234 5698 7654 32"));
        assert!(iban("DE89370400440532013000"));
        assert!(!iban("GB82 WEST 1234 5698 7654 33"));
    }

    #[test]
    fn every_pattern_compiles_as_regex() {
        for p in PATTERNS {
            regex_automata::meta::Regex::new(p.regex).unwrap_or_else(|e| panic!("{}: {e}", p.name));
        }
    }
}
