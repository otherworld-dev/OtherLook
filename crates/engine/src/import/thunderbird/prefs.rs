//! Reader for Thunderbird's `prefs.js`: a list of `user_pref("key", value);` lines whose
//! arguments are JSON-compatible.

use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq)]
pub enum PrefValue {
    Str(String),
    Int(i64),
    Bool(bool),
}

#[derive(Debug, Clone, Default)]
pub struct Prefs(HashMap<String, PrefValue>);

impl Prefs {
    /// Parse the text of a prefs.js. Lines that aren't a pref call, or don't parse, are skipped.
    pub fn parse(text: &str) -> Prefs {
        let mut map = HashMap::new();
        for line in text.lines() {
            let line = line.trim();
            let is_pref = ["user_pref(", "pref(", "sticky_pref("]
                .iter()
                .any(|p| line.starts_with(p));
            if !is_pref {
                continue;
            }
            let (Some(open), Some(close)) = (line.find('('), line.rfind(')')) else {
                continue;
            };
            if close <= open {
                continue;
            }
            // Mozilla's writer leaves raw tabs and other control characters inside strings,
            // which JSON refuses; escape them first.
            let inner = escape_controls(&line[open + 1..close]);
            let Ok((key, value)) =
                serde_json::from_str::<(String, serde_json::Value)>(&format!("[{inner}]"))
            else {
                continue;
            };
            let value = match value {
                serde_json::Value::String(s) => PrefValue::Str(s),
                serde_json::Value::Bool(b) => PrefValue::Bool(b),
                serde_json::Value::Number(n) => match n.as_i64() {
                    Some(i) => PrefValue::Int(i),
                    None => continue,
                },
                _ => continue,
            };
            map.insert(key, value);
        }
        Prefs(map)
    }

    pub fn str(&self, key: &str) -> Option<&str> {
        match self.0.get(key) {
            Some(PrefValue::Str(s)) => Some(s),
            _ => None,
        }
    }

    pub fn int(&self, key: &str) -> Option<i64> {
        match self.0.get(key) {
            Some(PrefValue::Int(i)) => Some(*i),
            _ => None,
        }
    }

    pub fn bool(&self, key: &str) -> Option<bool> {
        match self.0.get(key) {
            Some(PrefValue::Bool(b)) => Some(*b),
            _ => None,
        }
    }
}

/// Replace raw control characters (below 0x20) with `\u00XX` escapes.
fn escape_controls(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if (c as u32) < 0x20 {
            out.push_str(&format!("\\u{:04x}", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_in_signature_is_kept() {
        let p = Prefs::parse("user_pref(\"a.sig\", \"one\ttwo\u{1}end\");\nuser_pref(\"a.n\", 3);\n");
        assert_eq!(p.str("a.sig"), Some("one\ttwo\u{1}end"));
        assert_eq!(p.int("a.n"), Some(3));
    }

    #[test]
    fn parses_pref_values() {
        let text = r#"// Mozilla User Preferences
/* comment */
user_pref("a.str", "say \"hi\" \\ back\nnew é");
user_pref("a.int", 42);
user_pref("a.neg", -7);
user_pref("a.yes", true);
user_pref("a.no", false);
pref("b.plain", "p");
sticky_pref("b.sticky", 1);
user_pref("broken", ;
"#;
        let p = Prefs::parse(text);
        assert_eq!(p.str("a.str"), Some("say \"hi\" \\ back\nnew é"));
        assert_eq!(p.int("a.int"), Some(42));
        assert_eq!(p.int("a.neg"), Some(-7));
        assert_eq!(p.bool("a.yes"), Some(true));
        assert_eq!(p.bool("a.no"), Some(false));
        assert_eq!(p.str("b.plain"), Some("p"));
        assert_eq!(p.int("b.sticky"), Some(1));
        assert_eq!(p.str("broken"), None);
        assert_eq!(p.int("a.str"), None);
        assert_eq!(p.str("missing"), None);
    }
}
