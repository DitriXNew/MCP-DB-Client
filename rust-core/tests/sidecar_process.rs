use serde_json::Value;
use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn process_exits_on_eof_and_keeps_stdout_json_only() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_rcore-sidecar"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(
            b"{\"id\":\"hello\",\"method\":\"info\"}\nnot json\n{\"id\":3,\"method\":\"info\"}\n",
        )
        .unwrap();
    // Closing the handle sends EOF; no shutdown request is needed.
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    let lines: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["id"], "hello");
    assert_eq!(lines[0]["result"]["protocol"], 1);
    assert_eq!(lines[1]["error"]["code"], "bad_payload");
    assert_eq!(lines[2]["id"], 3);
}

#[test]
fn malformed_and_bounded_lines_recover() {
    use serde_json::json;
    let mut child = Command::new(env!("CARGO_BIN_EXE_rcore-sidecar"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || {
        input
            .write_all(b" \r\n\n\xff\n{\"id\":7,\"method\":\"info\",\"extra\":true}\n")
            .unwrap();
        input.write_all(&vec![b'x'; 8 * 1024 * 1024 + 1]).unwrap();
        input.write_all(b"\n").unwrap();
        writeln!(
            input,
            "{}",
            json!({"id":8,"method":"embed","params":{"texts":["я".repeat(65537)],"role":"query"}})
        )
        .unwrap();
        input
            .write_all(b"{\"id\":9,\"method\":\"info\"}\n")
            .unwrap();
    });
    let output = child.wait_with_output().unwrap();
    writer.join().unwrap();
    assert!(output.status.success());
    let lines: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 5);
    assert_eq!(lines[0]["error"]["code"], "bad_payload");
    assert_eq!(lines[1]["id"], 7);
    assert_eq!(lines[1]["error"]["code"], "bad_payload");
    assert_eq!(lines[2]["error"]["code"], "request_too_large");
    assert_eq!(lines[3]["error"]["code"], "text_too_large");
    assert_eq!(lines[4]["id"], 9);
}

#[cfg(target_os = "linux")]
#[test]
fn parent_pid_mismatch_is_error() {
    let out = Command::new(env!("CARGO_BIN_EXE_rcore-sidecar"))
        .env("RCORE_SIDECAR_PARENT_PID", "2147483647")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("parent PID mismatch"));
    assert!(out.stdout.is_empty());
}

#[cfg(feature = "sidecar-model")]
#[test]
#[cfg_attr(
    not(sidecar_test_model),
    ignore = "requires RCORE_SIDECAR_TEST_MODEL_DIR"
)]
fn real_model_stdout_and_microbatch() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use serde_json::json;
    let path = std::env::var("RCORE_SIDECAR_TEST_MODEL_DIR").expect("set model dir");
    let config = |batch| json!({"method":"configure","params":{"model_path":path,"model_file":"model-int8.onnx","truncate_dim":256,"micro_batch":batch}});
    let texts = vec![
        "Получить значение".to_string(),
        "abc".repeat(400),
        "another method".to_string(),
    ];
    let request = json!({"method":"embed","params":{"texts":texts,"role":"document"}});
    let requests = [
        config(1),
        request.clone(),
        config(4),
        request,
        json!({"method":"configure","params":{"model_path":"missing"}}),
    ];
    let mut child = Command::new(env!("CARGO_BIN_EXE_rcore-sidecar"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for r in requests {
        writeln!(stdin, "{r}").unwrap();
    }
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let lines: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 5);
    for line in &lines[..4] {
        assert_eq!(line["ok"], true, "{line}");
    }
    assert_eq!(lines[4]["error"]["code"], "model_load_failed");
    assert!(String::from_utf8_lossy(&output.stderr).contains("model_load_failed"));
    let decode = |v: &Value| {
        STANDARD
            .decode(v.as_str().unwrap())
            .unwrap()
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()) as f64)
            .collect::<Vec<_>>()
    };
    for (one, mixed) in lines[1]["result"]["vectors"]
        .as_array()
        .unwrap()
        .iter()
        .zip(lines[3]["result"]["vectors"].as_array().unwrap())
    {
        let a = decode(one);
        let b = decode(mixed);
        assert_eq!(a.len(), 256);
        assert_eq!(b.len(), 256);
        let cosine = a.iter().zip(&b).map(|(x, y)| x * y).sum::<f64>()
            / (a.iter().map(|x| x * x).sum::<f64>() * b.iter().map(|x| x * x).sum::<f64>()).sqrt();
        assert!(cosine >= 0.995, "microbatch cosine {cosine}");
    }
}
