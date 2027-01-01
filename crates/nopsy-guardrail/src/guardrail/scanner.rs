//! 정규식 기반 스캐너: 후보 탐색(meta regex) + 검증기 + 경계 규칙, 그리고 Hold-back용 DFA liveness.

use regex_automata::{
    Anchored, Input, MatchKind,
    dfa::{Automaton, dense},
    meta,
    util::syntax,
};

use super::patterns::{Boundary, PATTERNS, PatternDef};

/// 어떤 패턴도 이보다 길게 일치하지 않는다(Hold-back 창 상한, 바이트).
pub const MAX_MATCH_LEN: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hit {
    pub start: usize,
    pub end: usize,
    pub def: usize,
}

pub struct Scanner {
    union: meta::Regex,
    per: Vec<meta::Regex>,
    live: dense::DFA<Vec<u32>>,
}

impl Default for Scanner {
    fn default() -> Self {
        Self::new()
    }
}

fn class_of(b: Boundary, c: char) -> bool {
    match b {
        Boundary::None => false,
        Boundary::Digit => c.is_ascii_digit(),
        Boundary::Alnum => c.is_ascii_alphanumeric(),
    }
}

impl Scanner {
    pub fn new() -> Self {
        let pats: Vec<&str> = PATTERNS.iter().map(|p| p.regex).collect();
        let union = meta::Regex::new_many(&pats).expect("패턴 표는 컴파일된다");
        let per = pats
            .iter()
            .map(|p| meta::Regex::new(p).expect("패턴 표는 컴파일된다"))
            .collect();
        // `All` 매치 종류: 우선순위로 스레드를 버리지 않아 어떤 패턴의 접두사든 살아 있는 동안 dead가 아니다.
        let live = dense::Builder::new()
            .configure(
                dense::Config::new()
                    .match_kind(MatchKind::All)
                    .start_kind(regex_automata::dfa::StartKind::Anchored)
                    .minimize(false),
            )
            .syntax(syntax::Config::new().unicode(false).utf8(false))
            .build_many(&pats)
            .expect("liveness DFA 빌드");
        Self { union, per, live }
    }

    pub fn def(&self, idx: usize) -> &'static PatternDef {
        &PATTERNS[idx]
    }

    /// `hay[from..]`에서 첫 번째 검증된 일치를 찾는다. `prev`는 `hay` 이전에 이미 소비된 마지막 문자.
    pub fn find(&self, hay: &str, mut from: usize, prev: Option<char>) -> Option<Hit> {
        while from <= hay.len() {
            let m = self.union.search(&Input::new(hay).span(from..hay.len()))?;
            let start = m.start();
            let before = hay[..start]
                .chars()
                .next_back()
                .or(if start == 0 { prev } else { None });
            for (idx, re) in self.per.iter().enumerate() {
                let Some(mm) = re.search(&Input::new(hay).anchored(Anchored::Yes).span(start..hay.len())) else {
                    continue;
                };
                let def = &PATTERNS[idx];
                let after = hay[mm.end()..].chars().next();
                let bad_edge = before.is_some_and(|c| class_of(def.boundary, c))
                    || after.is_some_and(|c| class_of(def.boundary, c));
                if !bad_edge && (def.validate)(&hay[start..mm.end()]) {
                    return Some(Hit {
                        start,
                        end: mm.end(),
                        def: idx,
                    });
                }
            }
            from = start + hay[start..].chars().next().map_or(1, char::len_utf8);
        }
        None
    }

    /// `s` 전체가 어떤 패턴의 (완성 가능한) 접두사인가. 일치 직후에도 더 길게 이어질 수 있는지 판단하는 데 쓴다.
    pub fn is_live(&self, s: &str) -> bool {
        self.live_from(s.as_bytes())
    }

    fn live_from(&self, bytes: &[u8]) -> bool {
        let Ok(mut sid) = self
            .live
            .start_state_forward(&Input::new(bytes).anchored(Anchored::Yes))
        else {
            return false;
        };
        for &b in bytes {
            sid = self.live.next_state(sid, b);
            if self.live.is_dead_state(sid) || self.live.is_quit_state(sid) {
                return false;
            }
        }
        true
    }

    /// `hay`의 접미부 중 어떤 패턴의 (완성 가능한) 접두사인 가장 이른 위치. 이 지점부터는 내보내면 안 된다.
    pub fn live_tail_start(&self, hay: &str) -> Option<usize> {
        let lo = hay.len().saturating_sub(MAX_MATCH_LEN);
        (lo..hay.len())
            .filter(|&i| hay.is_char_boundary(i))
            .find(|&i| self.live_from(&hay.as_bytes()[i..]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(s: &Scanner, h: &Hit) -> &'static str {
        s.def(h.def).name
    }

    #[test]
    fn finds_secrets_and_pii_with_validation() {
        let s = Scanner::new();
        let t = "key sk-abcdefghijklmnopqrstuvwxyz0123 ok";
        let h = s.find(t, 0, None).unwrap();
        assert_eq!(
            (name(&s, &h), &t[h.start..h.end]),
            ("secret_openai", "sk-abcdefghijklmnopqrstuvwxyz0123")
        );
        let t = "내 번호 010-1234-5678 입니다";
        let h = s.find(t, 0, None).unwrap();
        assert_eq!((name(&s, &h), &t[h.start..h.end]), ("pii_kr_phone", "010-1234-5678"));
        let t = "card 4111 1111 1111 1111.";
        let h = s.find(t, 0, None).unwrap();
        assert_eq!(&t[h.start..h.end], "4111 1111 1111 1111");
        assert!(s.find("card 4111 1111 1111 1112.", 0, None).is_none(), "Luhn 실패");
        let h = s.find("mail me: a.b+c@ex-ample.co.kr!", 0, None).unwrap();
        assert_eq!(name(&s, &h), "pii_email");
    }

    #[test]
    fn digit_boundary_rejects_embedded_runs() {
        let s = Scanner::new();
        assert!(s.find("99010112345689", 0, None).is_none(), "14자리 숫자열의 일부");
        assert!(s.find("x", 0, None).is_none());
        let t = "900101-1234568";
        assert!(s.find(t, 0, Some('7')).is_none(), "앞서 소비된 문자가 숫자");
        assert!(s.find(t, 0, Some(' ')).is_some());
    }

    #[test]
    fn live_tail_holds_only_possible_prefixes() {
        let s = Scanner::new();
        assert_eq!(s.live_tail_start("hello world "), None);
        assert_eq!(
            s.live_tail_start("hello world"),
            Some(6),
            "이메일 로컬 파트일 수 있는 마지막 단어"
        );
        assert_eq!(s.live_tail_start("hello sk-abc"), Some(6));
        assert_eq!(s.live_tail_start("tel 010-12"), Some(4));
        assert_eq!(s.live_tail_start("a@b"), Some(0));
        assert_eq!(s.live_tail_start("x -----BEGIN RSA PRIV"), Some(2));
        assert_eq!(s.live_tail_start("[[PII:EMA"), Some(0));
        assert_eq!(s.live_tail_start("안녕 한글"), None, "멀티바이트는 접두사가 아님");
    }
}
