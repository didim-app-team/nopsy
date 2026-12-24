//! 검사 대상 텍스트 필드 방문자. 모델명·URL·바이너리·툴 스키마는 건드리지 않는다.

use serde_json::Value;

type Visit<'a> = &'a mut dyn FnMut(&mut String);

fn visit_str_or_list(v: &mut Value, f: Visit) {
    match v {
        Value::String(s) => f(s),
        Value::Array(a) => a.iter_mut().for_each(|x| visit_str_or_list(x, f)),
        _ => {}
    }
}

fn visit_content(v: &mut Value, f: Visit) {
    match v {
        Value::String(s) => f(s),
        Value::Array(parts) => {
            for p in parts {
                if let Some(Value::String(s)) = p.get_mut("text") {
                    f(s);
                }
            }
        }
        _ => {}
    }
}

fn visit_tool_calls(m: &mut Value, f: Visit) {
    if let Some(Value::Array(calls)) = m.get_mut("tool_calls") {
        for c in calls {
            if let Some(Value::String(s)) = c.pointer_mut("/function/arguments") {
                f(s);
            }
        }
    }
}

/// 요청 본문(OpenAI 형태) 중 사용자·시스템·툴 결과 텍스트.
pub fn visit_input_texts(body: &mut Value, f: Visit) {
    if let Some(Value::Array(msgs)) = body.get_mut("messages") {
        for m in msgs {
            if let Some(c) = m.get_mut("content") {
                visit_content(c, f);
            }
            visit_tool_calls(m, f);
        }
    }
    for k in ["prompt", "input", "query"] {
        if let Some(v) = body.get_mut(k) {
            visit_str_or_list(v, f);
        }
    }
    if let Some(Value::Array(docs)) = body.get_mut("documents") {
        for d in docs {
            match d {
                Value::String(s) => f(s),
                Value::Object(_) => {
                    if let Some(Value::String(s)) = d.get_mut("text") {
                        f(s);
                    }
                }
                _ => {}
            }
        }
    }
}

/// 비스트리밍 응답의 모델 생성 텍스트(채팅·완성·STT).
pub fn visit_output_texts(v: &mut Value, f: Visit) {
    if let Some(Value::Array(choices)) = v.get_mut("choices") {
        for c in choices {
            if let Some(m) = c.get_mut("message") {
                for k in ["content", "reasoning_content", "reasoning"] {
                    if let Some(x) = m.get_mut(k) {
                        visit_content(x, f);
                    }
                }
                visit_tool_calls(m, f);
            }
            if let Some(Value::String(s)) = c.get_mut("text") {
                f(s);
            }
        }
    }
    if let Some(Value::String(s)) = v.get_mut("text") {
        f(s);
    }
    if let Some(Value::Array(segs)) = v.get_mut("segments") {
        for seg in segs {
            if let Some(Value::String(s)) = seg.get_mut("text") {
                f(s);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn collect(f: impl FnOnce(&mut dyn FnMut(&mut String))) -> Vec<String> {
        let mut out = Vec::new();
        f(&mut |s: &mut String| out.push(s.clone()));
        out
    }

    #[test]
    fn input_visits_only_text_fields() {
        let mut b = json!({
            "model": "secret-model-name",
            "messages": [
                {"role":"system","content":"sys"},
                {"role":"user","content":[{"type":"text","text":"hello"},{"type":"image_url","image_url":{"url":"data:image/png;base64,AA=="}}]},
                {"role":"assistant","content":null,"tool_calls":[{"function":{"name":"f","arguments":"{\"a\":1}"}}]},
            ],
            "prompt": "p", "input": ["i1", "i2", 5], "query": "q",
            "documents": ["d1", {"text":"d2"}],
        });
        let got = collect(|f| visit_input_texts(&mut b, f));
        assert_eq!(got, ["sys", "hello", "{\"a\":1}", "p", "i1", "i2", "q", "d1", "d2"]);
    }

    #[test]
    fn output_visits_message_text_and_stt() {
        let mut b = json!({"choices":[{"message":{"content":"c","reasoning_content":"r"}},{"text":"t"}],"text":"stt","segments":[{"text":"s1"}]});
        assert_eq!(collect(|f| visit_output_texts(&mut b, f)), ["c", "r", "t", "stt", "s1"]);
    }

    #[test]
    fn mutation_is_written_back() {
        let mut b = json!({"messages":[{"role":"user","content":"x"}]});
        visit_input_texts(&mut b, &mut |s| s.push('!'));
        assert_eq!(b["messages"][0]["content"], "x!");
    }
}
