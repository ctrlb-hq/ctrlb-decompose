use serde_json::{Map, Value};
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use crate::extraction::drain3::{Config, TypedVariable, classify_variable};
use crate::extraction::pipeline::{ClpDrainPipeline, PipelineParsedLog};
use crate::scoring::LogLevel;
use crate::types::PatternID;

const MAP_KEY_LIMIT: usize = 20;

enum Field {
    Value(String),
    Text(String),
}

pub struct StructuredParser {
    text: ClpDrainPipeline,
    child_names: HashMap<String, HashSet<String>>,
}

impl StructuredParser {
    pub fn new(config: Config) -> Self {
        Self {
            text: ClpDrainPipeline::new(config),
            child_names: HashMap::new(),
        }
    }

    pub fn parse(
        &mut self,
        line: &str,
        stripped: &str,
        level: Option<LogLevel>,
    ) -> Option<PipelineParsedLog> {
        let rest = stripped.trim_start();
        let rest = rest.strip_prefix("<TS>").map_or(rest, str::trim_start);
        if !rest.starts_with('{') {
            return None;
        }
        let json = line[line.find('{')?..].trim_end();
        let Value::Object(record) = serde_json::from_str::<Value>(json).ok()? else {
            return None;
        };

        let mut fields = Vec::new();
        self.flatten("", &record, &mut fields);
        fields.sort_by(|a, b| {
            let plain = |field: &Field| matches!(field, Field::Value(_));
            (plain(&a.1), &a.0).cmp(&(plain(&b.1), &b.0))
        });

        let mut tokens = Vec::new();
        let mut variables = Vec::new();
        let mut token_slot_counts = Vec::new();
        let mut embedded_tokens = Vec::new();
        let mut hasher = DefaultHasher::new();
        level.hash(&mut hasher);

        for (key, field) in fields {
            key.hash(&mut hasher);
            match field {
                Field::Value(raw) => {
                    token_slot_counts.push((tokens.len(), 1));
                    tokens.push(format!("{key}=<*>"));
                    variables.push(TypedVariable {
                        var_type: classify_variable(&raw),
                        raw,
                    });
                }
                Field::Text(text) => {
                    let parsed = self.text.process_line_with_level(&text, level);
                    parsed.pattern_id.hash(&mut hasher);
                    tokens.push(format!("{key}=["));
                    let offset = tokens.len();
                    token_slot_counts.extend(
                        parsed
                            .token_slot_counts
                            .iter()
                            .map(|(position, count)| (position + offset, *count)),
                    );
                    embedded_tokens.extend(
                        parsed
                            .embedded_tokens
                            .into_iter()
                            .map(|(position, raw)| (position + offset, raw)),
                    );
                    tokens.extend(parsed.display_template.split_whitespace().map(String::from));
                    tokens.push("]".to_string());
                    variables.extend(parsed.variables);
                }
            }
        }

        let top_bit = PatternID::BITS.min(53) - 1;
        let pattern_id = (hasher.finish() as PatternID & ((1 << top_bit) - 1)) | (1 << top_bit);

        Some(PipelineParsedLog {
            pattern_id,
            display_template: tokens.join(" "),
            variables,
            token_slot_counts,
            embedded_tokens,
            count: 0,
        })
    }

    fn flatten(
        &mut self,
        prefix: &str,
        object: &Map<String, Value>,
        out: &mut Vec<(String, Field)>,
    ) {
        for (key, value) in object {
            let key = key.split_whitespace().collect::<Vec<_>>().join("_");
            let key = if prefix.is_empty() {
                key
            } else {
                format!("{prefix}.{key}")
            };
            match value {
                Value::Object(child) if self.is_map(&key, child) => {
                    out.push((key, Field::Value(value.to_string())))
                }
                Value::Object(child) => self.flatten(&key, child, out),
                Value::String(s) if s.split_whitespace().nth(1).is_some() => {
                    out.push((key, Field::Text(s.clone())))
                }
                Value::String(s) => out.push((key, Field::Value(s.clone()))),
                Value::Null => out.push((key, Field::Value(String::new()))),
                other => out.push((key, Field::Value(other.to_string()))),
            }
        }
    }

    fn is_map(&mut self, key: &str, object: &Map<String, Value>) -> bool {
        let names = self.child_names.entry(key.to_string()).or_default();
        for name in object.keys() {
            if names.len() > MAP_KEY_LIMIT {
                break;
            }
            names.insert(name.clone());
        }
        names.len() > MAP_KEY_LIMIT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(parser: &mut StructuredParser, line: &str) -> Option<PipelineParsedLog> {
        parser.parse(line, line, None)
    }

    #[test]
    fn test_only_json_objects_are_structured() {
        let mut parser = StructuredParser::new(Config::default());
        assert!(parse(&mut parser, r#"{"action":"BLOCK","uri":"/x"}"#).is_some());
        assert!(
            parser
                .parse("t {\"a\":1}", "<TS> {\"a\":1}", None)
                .is_some()
        );
        for line in [
            "2024-01-15 ERROR connection to 10.0.0.1 failed",
            r#"ERROR request failed {"id":5}"#,
            r#"{"id": broken json"#,
            r#"["a","b"]"#,
        ] {
            assert!(parse(&mut parser, line).is_none(), "{line}");
        }
    }

    #[test]
    fn test_text_values_go_through_drain() {
        let mut parser = StructuredParser::new(Config::default());
        let line = |user: &str| format!(r#"{{"svc":"cart","msg":"User {user} logged in"}}"#);
        let first = parse(&mut parser, &line("shivam_12")).unwrap();
        let second = parse(&mut parser, &line("shivam_22")).unwrap();
        assert_eq!(first.pattern_id, second.pattern_id);
        assert!((1 << 52..1 << 53).contains(&(first.pattern_id as u64)));
        let error = parser.parse(
            &line("shivam_12"),
            &line("shivam_12"),
            Some(LogLevel::Error),
        );
        assert_ne!(error.unwrap().pattern_id, first.pattern_id);
        assert_eq!(
            second.display_template,
            "msg=[ User <*> logged in ] svc=<*>"
        );
        let raw: Vec<_> = second.variables.iter().map(|v| v.raw.as_str()).collect();
        assert_eq!(raw, ["shivam_22", "cart"]);
    }

    #[test]
    fn test_objects_with_changing_keys_become_one_value() {
        let mut parser = StructuredParser::new(Config::default());
        let line = |i: usize| format!(r#"{{"req":{{"uri":"/x"}},"cookies":{{"c{i}":"v"}}}}"#);
        for i in 0..=MAP_KEY_LIMIT {
            parse(&mut parser, &line(i));
        }
        let learned = parse(&mut parser, &line(99)).unwrap();
        assert_eq!(learned.display_template, "cookies=<*> req.uri=<*>");
        assert_eq!(learned.variables[0].raw, r#"{"c99":"v"}"#);
    }
}
