use serde_json::{Map, Value};
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use crate::extraction::drain3::{Config, TypedVariable, classify_variable};
use crate::extraction::pipeline::{ClpDrainPipeline, PipelineParsedLog};
use crate::scoring::{LogLevel, parse_log_level};
use crate::types::PatternID;

const MAP_KEY_LIMIT: usize = 20;
const TEXT_FIELD_LIMIT: usize = 64;

enum Field {
    Value(String),
    Text(String),
}

pub struct StructuredParser {
    config: Config,
    text_fields: HashMap<String, ClpDrainPipeline>,
    shared_text: ClpDrainPipeline,
    child_names: HashMap<String, (HashSet<String>, usize, bool)>,
}

impl StructuredParser {
    pub fn new(config: Config) -> Self {
        Self {
            shared_text: ClpDrainPipeline::new(config.clone()),
            config,
            text_fields: HashMap::new(),
            child_names: HashMap::new(),
        }
    }

    pub fn parse(
        &mut self,
        line: &str,
        stripped: &str,
        level: Option<LogLevel>,
    ) -> Option<(PipelineParsedLog, Option<LogLevel>)> {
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

        let level = level.or_else(|| {
            fields
                .iter()
                .filter_map(|(_, field)| match field {
                    Field::Value(raw) => parse_log_level(raw.as_bytes()),
                    Field::Text(_) => None,
                })
                .max_by(|a, b| a.weight().total_cmp(&b.weight()))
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
                    let pipeline = if self.text_fields.len() < TEXT_FIELD_LIMIT
                        || self.text_fields.contains_key(&key)
                    {
                        let config = &self.config;
                        self.text_fields
                            .entry(key.clone())
                            .or_insert_with(|| ClpDrainPipeline::new(config.clone()))
                    } else {
                        &mut self.shared_text
                    };
                    let parsed = pipeline.process_line_with_level(&text, level);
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

        let parsed = PipelineParsedLog {
            pattern_id,
            display_template: tokens.join(" "),
            variables,
            token_slot_counts,
            embedded_tokens,
            count: 0,
        };
        Some((parsed, level))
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
        let (names, widest, is_map) = self.child_names.entry(key.to_string()).or_default();
        if !*is_map {
            *widest = (*widest).max(object.len());
            names.extend(object.keys().cloned());
            *is_map = names.len() > MAP_KEY_LIMIT && names.len() > 2 * *widest;
        }
        *is_map
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(parser: &mut StructuredParser, line: &str) -> Option<PipelineParsedLog> {
        parser.parse(line, line, None).map(|(parsed, _)| parsed)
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
        assert_ne!(error.unwrap().0.pattern_id, first.pattern_id);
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
            let parsed = parse(&mut parser, &line(i)).unwrap();
            if i < 3 {
                assert!(parsed.display_template.starts_with("cookies.c"));
            }
        }
        let learned = parse(&mut parser, &line(99)).unwrap();
        assert_eq!(learned.display_template, "cookies=<*> req.uri=<*>");
        assert_eq!(learned.variables[0].raw, r#"{"c99":"v"}"#);
        let cookies: Map<String, Value> = (0..11).map(|i| (format!("c{i}"), "v".into())).collect();
        let wide = serde_json::json!({ "req": { "uri": "/x" }, "cookies": cookies }).to_string();
        let still = parse(&mut parser, &wide).unwrap();
        assert_eq!(still.display_template, "cookies=<*> req.uri=<*>");
    }

    #[test]
    fn test_level_values_split_patterns() {
        let mut parser = StructuredParser::new(Config::default());
        let line =
            |level: &str| format!(r#"{{"log.level":"{level}","msg":"payment declined now"}}"#);
        let error = parse(&mut parser, &line("error")).unwrap();
        let info = parse(&mut parser, &line("info")).unwrap();
        assert_ne!(error.pattern_id, info.pattern_id);
        assert_eq!(
            error.display_template,
            "msg=[ payment declined now ] log.level=<*>"
        );
    }

    #[test]
    fn test_wide_fixed_objects_stay_flattened() {
        let mut parser = StructuredParser::new(Config::default());
        let object: Map<String, Value> = (0..MAP_KEY_LIMIT + 5)
            .map(|i| (format!("k{i}"), Value::from(i)))
            .collect();
        let line = serde_json::json!({ "req": object }).to_string();
        for _ in 0..3 {
            let parsed = parse(&mut parser, &line).unwrap();
            assert!(parsed.display_template.starts_with("req.k0=<*>"));
        }
    }

    #[test]
    fn test_text_fields_cluster_separately() {
        let mut parser = StructuredParser::new(Config::default());
        parse(
            &mut parser,
            r#"{"event":"payment request accepted by gateway"}"#,
        );
        let parsed = parse(
            &mut parser,
            r#"{"reason":"payment request rejected by gateway"}"#,
        )
        .unwrap();
        assert_eq!(
            parsed.display_template,
            "reason=[ payment request rejected by gateway ]"
        );
    }
}
