use std::process::Command;

fn run_cli(args: &[&str]) -> (String, String, bool) {
    let output = Command::new(env!("CARGO_BIN_EXE_ctrlb-decompose"))
        .args(args)
        .output()
        .expect("failed to execute");

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    (stdout, stderr, output.status.success())
}

#[test]
fn test_human_output_sample_log() {
    let (stdout, _, success) = run_cli(&["--no-banner", "tests/fixtures/sample.log"]);
    assert!(success);
    assert!(stdout.contains("Pattern #1"));
    assert!(stdout.contains("occurrences"));
    assert!(stdout.contains("Variables:"));
}

#[test]
fn test_llm_output_sample_log() {
    let (stdout, _, success) = run_cli(&["--llm", "tests/fixtures/sample.log"]);
    assert!(success);
    assert!(stdout.contains("## Log Analysis:"));
    assert!(stdout.contains("### Patterns"));
}

#[test]
fn test_json_output_valid() {
    let (stdout, _, success) = run_cli(&["--json", "tests/fixtures/sample.log"]);
    assert!(success);
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("invalid JSON output");
    assert_eq!(parsed["version"], "0.1.0");
    assert!(parsed["summary"]["total_lines"].as_u64().unwrap() > 0);
    assert!(parsed["patterns"].as_array().unwrap().len() > 0);
}

#[test]
fn test_top_flag_limits_patterns() {
    let (stdout, _, success) = run_cli(&["--json", "--top", "1", "tests/fixtures/sample.log"]);
    assert!(success);
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("invalid JSON");
    assert_eq!(parsed["patterns"].as_array().unwrap().len(), 1);
}

#[test]
fn test_context_includes_examples() {
    let (stdout, _, success) = run_cli(&["--json", "--context", "2", "tests/fixtures/sample.log"]);
    assert!(success);
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("invalid JSON");
    let patterns = parsed["patterns"].as_array().unwrap();
    // At least the first pattern should have example lines
    let examples = patterns[0]["example_lines"].as_array().unwrap();
    assert!(examples.len() <= 2);
    assert!(!examples.is_empty());
}

#[test]
fn test_quiet_suppresses_stderr() {
    let (_, stderr, success) = run_cli(&["-q", "tests/fixtures/sample.log"]);
    assert!(success);
    assert!(
        !stderr.contains("Processed"),
        "stderr should be suppressed with -q"
    );
}

#[test]
fn test_stdin_input() {
    let output = Command::new(env!("CARGO_BIN_EXE_ctrlb-decompose"))
        .args(["--no-banner", "-q", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            if let Some(ref mut stdin) = child.stdin {
                writeln!(stdin, "INFO request completed in 45ms")?;
                writeln!(stdin, "INFO request completed in 32ms")?;
                writeln!(stdin, "ERROR timeout after 5000ms")?;
            }
            child.wait_with_output()
        })
        .expect("failed to run");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success());
    assert!(stdout.contains("Pattern #"));
}

fn analyze_json(input: &str) -> serde_json::Value {
    serde_json::from_str(&analyze_output(
        input,
        ctrlb_decompose::types::OutputMode::Json,
    ))
    .unwrap()
}

fn analyze_output(input: &str, output_mode: ctrlb_decompose::types::OutputMode) -> String {
    use ctrlb_decompose::{format::format_output, process_log_text, types::FormatOptions};
    let opts = FormatOptions {
        top: 20,
        context: 2,
        no_color: true,
        no_banner: true,
        output_mode,
    };
    let analysis = process_log_text(input, &opts);
    format_output(&analysis.store, &opts, &analysis.scores)
}

fn assert_slots(pattern: &serde_json::Value, expected: &[(&str, &[&str])]) {
    let slots = pattern["variables"].as_array().unwrap();
    assert_eq!(slots.len(), expected.len());
    for (index, (slot, (var_type, values))) in slots.iter().zip(expected).enumerate() {
        assert_eq!(slot["slot"], index);
        assert_eq!(slot["type"], *var_type);
        let mut actual: Vec<_> = slot["top_values"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| {
                assert_eq!(value["count"], 1);
                value["value"].as_str().unwrap()
            })
            .collect();
        actual.sort_unstable();
        let mut expected_values = values.to_vec();
        expected_values.sort_unstable();
        assert_eq!(actual, expected_values, "slot {index}");
        if *var_type == "Integer" || *var_type == "Float" {
            let numbers: Vec<f64> = values.iter().map(|value| value.parse().unwrap()).collect();
            let numeric = &slot["numeric"];
            let mean = numbers.iter().sum::<f64>() / numbers.len() as f64;
            assert_eq!(numeric["mean"], (mean * 10.0).round() / 10.0);
            assert_eq!(
                numeric["min"],
                numbers.iter().copied().reduce(f64::min).unwrap()
            );
            assert_eq!(
                numeric["max"],
                numbers.iter().copied().reduce(f64::max).unwrap()
            );
        } else {
            assert!(slot.get("numeric").is_none(), "slot {index}: {slot}");
        }
    }
}

#[test]
fn test_path_and_elapsed_slots_through_library() {
    let output = analyze_json("request path=/foo/1 elapsed=10\nrequest path=/bar/2 elapsed=20\n");
    assert_eq!(output["summary"]["pattern_count"], 1);
    let pattern = &output["patterns"][0];
    assert_eq!(pattern["template"], "request <*> elapsed=<*>");
    assert_eq!(pattern["count"], 2);
    assert_slots(
        pattern,
        &[
            ("String", &["path=/foo/1", "path=/bar/2"]),
            ("Integer", &["10", "20"]),
        ],
    );
}

#[test]
fn test_new_wildcard_does_not_shift_existing_slots() {
    let output = analyze_json("INFO start accepted count=10\nINFO start rejected count=20\n");
    assert_eq!(output["summary"]["pattern_count"], 1);
    let pattern = &output["patterns"][0];
    assert_eq!(pattern["template"], "INFO start <*> count=<*>");
    assert_eq!(pattern["count"], 2);
    assert_slots(
        pattern,
        &[
            ("String", &["accepted", "rejected"]),
            ("Integer", &["10", "20"]),
        ],
    );
    assert_eq!(pattern["variables"][1]["label"], "count");
}

#[test]
fn test_widening_collapses_multiple_slots_and_adds_new_slots() {
    let output = analyze_json(concat!(
        "INFO route=/foo/1/2 action accepted elapsed=10 end\n",
        "INFO route=/bar/3/4 action rejected elapsed=20 tail\n",
    ));
    assert_eq!(output["summary"]["pattern_count"], 1);
    let pattern = &output["patterns"][0];
    assert_eq!(pattern["template"], "INFO <*> action <*> elapsed=<*> <*>");
    assert_eq!(pattern["count"], 2);
    assert_slots(
        pattern,
        &[
            ("String", &["route=/foo/1/2", "route=/bar/3/4"]),
            ("String", &["accepted", "rejected"]),
            ("Integer", &["10", "20"]),
            ("String", &["end", "tail"]),
        ],
    );
}

#[test]
fn test_embedded_wildcard_labels_through_library() {
    let input = "INFO method=GET completed in 42\n";
    let output = analyze_json(input);
    let pattern = &output["patterns"][0];
    assert_eq!(pattern["template"], "INFO method=<*> completed in <*>");
    assert_slots(pattern, &[("String", &["GET"]), ("Integer", &["42"])]);
    assert_eq!(pattern["variables"][0]["label"], "method");
    assert_eq!(pattern["variables"][1]["label"], "duration_ms");

    let llm = analyze_output(input, ctrlb_decompose::types::OutputMode::Llm);
    assert!(
        llm.contains("INFO method={method} completed in {duration_ms}"),
        "{llm}"
    );
    assert!(llm.contains("method: GET(100%)"), "{llm}");
    assert!(llm.contains("duration_ms: mean=42"), "{llm}");
}

#[test]
fn test_multiple_embedded_wildcards_do_not_shift_later_labels() {
    let input = "INFO metrics=10,20 completed in 42\n";
    let output = analyze_json(input);
    let variables = &output["patterns"][0]["variables"];
    assert_eq!(variables[0]["label"], "metrics");
    assert_eq!(variables[2]["label"], "duration_ms");
    let llm = analyze_output(input, ctrlb_decompose::types::OutputMode::Llm);
    assert!(
        llm.contains("INFO metrics={metrics},{n2} completed in {duration_ms}"),
        "{llm}"
    );
}

#[test]
fn test_interleaved_wildcard_slots_through_library() {
    // Literal wildcard tokens seed a cluster without changing its slot layout.
    // Subsequent lines exercise decoding inside all three wildcard positions.
    let output = analyze_json(concat!(
        "<*> metrics=10,deadbeef,2.50 <*> more=30,0xface,4.50 <*>\n",
        "route(/foo/1,0xabc1,1.25) metrics=20,cafebabe,7.50 phase(/v4/44,deadbeef,8.75) more=40,0xbeef,9.50 end(/v5/55,cd34,10.75)\n",
    ));
    assert_eq!(output["summary"]["pattern_count"], 1);
    let pattern = &output["patterns"][0];
    assert_eq!(
        pattern["template"],
        "<*> metrics=<*>,<*>,<*> <*> more=<*>,<*>,<*> <*>"
    );
    assert_eq!(pattern["count"], 2);
    assert_slots(
        pattern,
        &[
            ("String", &["<*>", "route(/foo/1,0xabc1,1.25)"]),
            ("Integer", &["10", "20"]),
            ("HexID", &["deadbeef", "cafebabe"]),
            ("Float", &["2.50", "7.50"]),
            ("String", &["<*>", "phase(/v4/44,deadbeef,8.75)"]),
            ("Integer", &["30", "40"]),
            ("HexID", &["0xface", "0xbeef"]),
            ("Float", &["4.50", "9.50"]),
            ("String", &["<*>", "end(/v5/55,cd34,10.75)"]),
        ],
    );
}

#[test]
fn test_path_slots_at_line_boundaries_through_library() {
    // Drain routes by the first tokens, so seed boundary wildcards explicitly.
    let output = analyze_json(concat!(
        "<*> INFO metrics=0,facefeed,1.25 done <*>\n",
        "/foo/1 INFO metrics=10,deadbeef,2.50 done /tail/3.25/ab12\n",
        "/bar/2 INFO metrics=20,cafebabe,7.50 done /end/4.75/cd34\n",
    ));
    assert_eq!(output["summary"]["pattern_count"], 1);
    let pattern = &output["patterns"][0];
    assert_eq!(pattern["template"], "<*> INFO metrics=<*>,<*>,<*> done <*>");
    assert_eq!(pattern["count"], 3);
    assert_slots(
        pattern,
        &[
            ("String", &["<*>", "/foo/1", "/bar/2"]),
            ("Integer", &["0", "10", "20"]),
            ("HexID", &["facefeed", "deadbeef", "cafebabe"]),
            ("Float", &["1.25", "2.50", "7.50"]),
            ("String", &["<*>", "/tail/3.25/ab12", "/end/4.75/cd34"]),
        ],
    );
}

#[test]
fn test_negative_integer_statistics() {
    let output = analyze_json("value -1\n");
    let slot = &output["patterns"][0]["variables"][0];
    assert_eq!(slot["type"], "Integer");
    for field in ["mean", "min", "max"] {
        assert_eq!(slot["numeric"][field], -1.0);
    }
}

#[test]
fn test_prose_level_words_keep_one_pattern() {
    for (input, template, count) in [
        (
            concat!(
                "Setting log level to debug for module a1\n",
                "Setting log level to info for module b2\n",
                "Setting log level to warn for module c3\n",
                "Setting log level to error for module d4\n",
            ),
            "Setting log level to <*> for module <*>",
            4,
        ),
        (
            "user info updated id=1\nuser email updated id=2\nuser phone updated id=3\n",
            "user <*> updated id=<*>",
            3,
        ),
    ] {
        let output = analyze_json(input);
        assert_eq!(output["summary"]["pattern_count"], 1, "{output}");
        assert_eq!(output["patterns"][0]["template"], template);
        assert_eq!(output["patterns"][0]["count"], count);
    }
}

#[test]
fn test_alert_and_emergency_prose_stay_info() {
    use ctrlb_decompose::{
        anomaly::{Anomaly, detect_anomalies},
        process_log_text,
        types::{FormatOptions, OutputMode},
    };

    for (input, count) in [
        (
            "2024-01-15T10:00:00Z Received alert from monitor id=1\n\
             2024-01-15T10:00:00Z Received alert from monitor id=1\n",
            2,
        ),
        ("Declared emergency maintenance window w=1\n", 1),
    ] {
        let output = analyze_json(input);
        assert_eq!(output["summary"]["pattern_count"], 1);
        assert_eq!(output["patterns"][0]["severity"], "info");
        assert_eq!(output["patterns"][0]["score"], count as f64);
        let analysis = process_log_text(
            input,
            &FormatOptions {
                top: 20,
                context: 0,
                no_color: true,
                no_banner: true,
                output_mode: OutputMode::Json,
            },
        );
        assert!(detect_anomalies(&analysis.store).iter().all(|flags| {
            flags
                .anomalies
                .iter()
                .all(|a| !matches!(a, Anomaly::HighErrorRate { .. }))
        }));
    }
}

#[test]
fn test_header_level_precedes_message_level_key() {
    let output = analyze_json(concat!(
        "2024-01-15T10:00:00Z ERROR failed to apply config level=info id=1\n",
        "2024-01-15T10:00:00Z ERROR failed to apply config level=warn id=2\n",
    ));
    assert_eq!(output["summary"]["pattern_count"], 1, "{output}");
    let pattern = &output["patterns"][0];
    assert_eq!(
        pattern["template"],
        "<TS> ERROR failed to apply config level=<*> id=<*>"
    );
    assert_eq!(pattern["count"], 2);
    assert_eq!(pattern["severity"], "error");
}

#[test]
fn test_syslog_relay_uses_application_timestamp() {
    let output = analyze_json(
        "Jan 15 14:22:01 web1 app[42]: 2024-01-15T14:22:01.123+0530 INFO request done in 12ms\n",
    );
    assert_eq!(
        output["summary"]["time_range"]["start"],
        "2024-01-15T08:52:01.123+00:00"
    );
    let template = output["patterns"][0]["template"].as_str().unwrap();
    assert!(template.contains("<TS> INFO request done"), "{template}");
}

#[test]
fn test_logger_header_levels_after_timestamp_removal() {
    use ctrlb_decompose::{
        process_log_text,
        scoring::LogLevel,
        types::{FormatOptions, OutputMode},
    };

    let opts = FormatOptions {
        top: 20,
        context: 0,
        no_color: true,
        no_banner: true,
        output_mode: OutputMode::Json,
    };
    for line in [
        "2024-01-15T10:00:00Z ERROR a b c d",
        "I, [2024-01-15T10:00:00Z #1]  ERROR -- : msg",
        "[Sat Jun 07 20:40:43 2025] [core:error] [pid 1] msg",
        "2024/01/15 14:22:01 [error] 123#0: msg",
        "Jan 15 14:22:01 web1 app[42]: ERROR msg",
        "ERROR:root:msg",
        "a b c 2024-01-15T10:00:00Z ERROR msg",
    ] {
        let analysis = process_log_text(line, &opts);
        let pattern = analysis.store.patterns.values().next().unwrap();
        assert_eq!(pattern.detected_level, Some(LogLevel::Error), "{line}");
    }
}

#[test]
fn test_raw_levels_partition_patterns() {
    for (error, info) in [
        ("level=ERROR operation=read", "level=INFO operation=read"),
        ("lvl=ERROR operation=read", "lvl=INFO operation=read"),
        (
            "severity=ERROR operation=read",
            "severity=INFO operation=read",
        ),
        (
            r#"{"level":"ERROR","operation":"read"}"#,
            r#"{"level":"INFO","operation":"read"}"#,
        ),
        (
            "2024-01-01T00:00:00Z ERROR a b c d",
            "2024-01-01T00:00:00Z INFO a b c d",
        ),
    ] {
        let input = format!("{error}\n{info}\n{error}\n{info}\n");
        let output = analyze_json(&input);
        let patterns = output["patterns"].as_array().unwrap();
        assert_eq!(patterns.len(), 2, "{input}");
        assert!(patterns.iter().all(|p| p["count"] == 2));
        let error = patterns.iter().find(|p| p["severity"] == "error").unwrap();
        assert!(error["score"].as_f64().unwrap() >= 20.0);
        assert!(patterns.iter().any(|p| p["severity"] == "info"));
        let llm = analyze_output(&input, ctrlb_decompose::types::OutputMode::Llm);
        assert!(llm.contains("### Critical Patterns"), "{llm}");
        let analysis = ctrlb_decompose::process_log_text(
            &input,
            &ctrlb_decompose::types::FormatOptions {
                top: 20,
                context: 0,
                no_color: true,
                no_banner: true,
                output_mode: ctrlb_decompose::types::OutputMode::Json,
            },
        );
        assert!(
            ctrlb_decompose::anomaly::detect_anomalies(&analysis.store)
                .iter()
                .any(|flags| {
                    flags.anomalies.iter().any(|a| {
                        matches!(a, ctrlb_decompose::anomaly::Anomaly::HighErrorRate { .. })
                    })
                })
        );
    }
}

#[test]
fn test_large_finite_output() {
    for input in ["value 1.0e308\n", "value 1.0e308\nvalue 1.0e308\n"] {
        let output = analyze_json(input);
        let numeric = &output["patterns"][0]["variables"][0]["numeric"];
        for field in ["mean", "min", "max"] {
            assert_eq!(numeric[field].as_f64(), Some(1.0e308), "{field}: {output}");
        }
        for mode in [
            ctrlb_decompose::types::OutputMode::Human,
            ctrlb_decompose::types::OutputMode::Llm,
        ] {
            let text = analyze_output(input, mode);
            assert!(!text.contains("inf") && !text.contains("NaN"), "{text}");
        }
    }
}

#[test]
fn test_levels_and_unmarked_lines_keep_distinct_identities() {
    let input = "2024-01-01T00:00:00Z ERROR a b c d\n2024-01-01T00:00:00Z FATAL a b c d\n2024-01-01T00:00:00Z WARN a b c d\n2024-01-01T00:00:00Z INFO a b c d\n2024-01-01T00:00:00Z DEBUG a b c d\n2024-01-01T00:00:00Z TRACE a b c d\n";
    let output = analyze_json(input);
    assert_eq!(output["patterns"].as_array().unwrap().len(), 6);
    let output = analyze_json("value 1 accepted a b c\nvalue 2 rejected a b c\n");
    assert_eq!(output["patterns"].as_array().unwrap().len(), 1);
    assert_eq!(output["patterns"][0]["count"], 2);
    let prefix = "x".repeat(100);
    let output = analyze_json(&format!("{prefix} ERROR a b c\n{prefix} INFO a b c\n"));
    assert_eq!(output["patterns"].as_array().unwrap().len(), 2);
}

#[test]
fn test_json_records_group_by_field_names() {
    let (stdout, _, success) = run_cli(&["--json", "tests/fixtures/structured.jsonl"]);
    assert!(success);
    let output: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        output["summary"]["time_range"]["start"],
        "2025-12-16T06:45:00+00:00"
    );
    let patterns = output["patterns"].as_array().unwrap();
    assert_eq!(
        (patterns.len(), &patterns[0]["count"]),
        (1, &6.into()),
        "{stdout}"
    );
    let variables = patterns[0]["variables"].as_array().unwrap();
    let action = variables.iter().find(|v| v["label"] == "action").unwrap();
    assert_eq!(action["top_values"][0]["value"], "ALLOW");
    assert_eq!(action["top_values"][1]["value"], "BLOCK");
}

#[test]
fn test_json_text_fields_keep_message_severity() {
    let line = |msg: &str| {
        format!(
            r#"{{"message":"{msg}","app":"cart","cluster":"prod-eu-1","container":"cart-7f9c","deployment":"cart-v2","environment":"production","host":"ip-10-0-0-1","kubernetes_namespace":"shop"}}"#
        ) + "\n"
    };
    let output =
        analyze_json(&(line("User shivam_12 logged in") + &line("Failed to write order 7")));
    let mut severities: Vec<_> = output["patterns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["severity"].as_str().unwrap())
        .collect();
    severities.sort();
    assert_eq!(severities, ["info", "warn"]);
}

#[test]
fn test_json_after_timestamp_is_structured() {
    let output = analyze_json(
        "2025-12-16T06:45:00Z {\"action\":\"ALLOW\",\"uri\":\"/x\"}\n\
         2025-12-16T06:45:01Z {\"action\":\"BLOCK\",\"uri\":\"/y\"}\n",
    );
    let patterns = output["patterns"].as_array().unwrap();
    assert_eq!(patterns.len(), 1, "{output}");
    assert_eq!(patterns[0]["template"], "action=<*> uri=<*>");
}

#[test]
fn test_json_text_templates_widen_in_place() {
    let line = |rest: &str| {
        format!(r#"{{"event":"same fixed note","msg":"retry {rest} now","svc":"cart"}}"#) + "\n"
    };
    let output = analyze_json(&(line("user=shivam_12") + &line("later")));
    let patterns = output["patterns"].as_array().unwrap();
    assert_eq!(patterns.len(), 1, "{output}");
    assert_eq!(
        patterns[0]["template"],
        "event=[ same fixed note ] msg=[ retry <*> now ] svc=<*>"
    );
    let values = |slot: &serde_json::Value| {
        let mut values: Vec<_> = slot["top_values"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["value"].as_str().unwrap().to_string())
            .collect();
        values.sort();
        values
    };
    let variables = patterns[0]["variables"].as_array().unwrap();
    assert_eq!(variables.len(), 2, "{output}");
    assert_eq!(values(&variables[0]), ["later", "user=shivam_12"]);
    assert_eq!(values(&variables[1]), ["cart"]);
}

#[test]
fn test_json_level_values_set_severity() {
    let output = analyze_json(concat!(
        r#"{"log.level":"error","msg":"payment declined now"}"#,
        "\n",
        r#"{"log.level":"error","msg":"payment declined now"}"#,
        "\n",
        r#"{"log.level":"info","msg":"payment declined now"}"#,
        "\n",
        r#"{"severityText":"ERROR","body":"cache warmed up"}"#,
        "\n",
    ));
    let mut severities: Vec<_> = output["patterns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["count"].as_u64().unwrap(),
                p["severity"].as_str().unwrap(),
            )
        })
        .collect();
    severities.sort();
    assert_eq!(severities, [(1, "error"), (1, "info"), (2, "error")]);
}
