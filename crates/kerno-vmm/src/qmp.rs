use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VcpuThreadMapping {
    pub cpu_index: u32,
    pub host_tid: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PpmFrame {
    pub width: u32,
    pub height: u32,
    pub rgb_bytes: Vec<u8>,
}

/// Direct zero-libvirt QMP Unix domain socket client.
pub struct QmpClient {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    pub qemu_version: String,
}

impl QmpClient {
    pub fn connect(socket_path: &Path) -> Result<Self, String> {
        let stream = UnixStream::connect(socket_path)
            .map_err(|e| format!("connect QMP {}: {e}", socket_path.display()))?;
        stream
            .set_read_timeout(Some(Duration::from_millis(1500)))
            .map_err(|e| format!("set_read_timeout: {e}"))?;
        stream
            .set_write_timeout(Some(Duration::from_millis(1500)))
            .map_err(|e| format!("set_write_timeout: {e}"))?;

        let writer = stream
            .try_clone()
            .map_err(|e| format!("clone QMP stream: {e}"))?;
        let mut reader = BufReader::new(stream);

        // 1. Read QMP greeting banner
        let mut banner_line = String::new();
        reader
            .read_line(&mut banner_line)
            .map_err(|e| format!("read QMP banner: {e}"))?;
        let banner: Value =
            serde_json::from_str(&banner_line).map_err(|e| format!("parse QMP banner: {e}"))?;
        let qemu_version = banner
            .pointer("/QMP/version/package")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| "QEMU x86-64-v3".to_string());

        let mut client = Self {
            reader,
            writer,
            qemu_version,
        };

        // 2. Negotiate capabilities
        client.execute_value(&json!({ "execute": "qmp_capabilities" }))?;
        Ok(client)
    }

    /// Sends an arbitrary raw QMP JSON payload and returns the non-event JSON response (ignoring asynchronous `event` notifications).
    pub fn execute_raw_json(&mut self, raw_json: &str) -> Result<String, String> {
        let parsed: Value =
            serde_json::from_str(raw_json).map_err(|e| format!("Invalid QMP JSON: {e}"))?;
        let resp = self.execute_value(&parsed)?;
        serde_json::to_string(&resp).map_err(|e| format!("serialize response: {e}"))
    }

    pub fn execute_value(&mut self, cmd: &Value) -> Result<Value, String> {
        let mut line = serde_json::to_string(cmd).map_err(|e| format!("encode QMP: {e}"))?;
        line.push('\n');
        self.writer
            .write_all(line.as_bytes())
            .map_err(|e| format!("write QMP: {e}"))?;
        self.writer.flush().map_err(|e| format!("flush QMP: {e}"))?;

        // Read lines until we get `return` or `error` (skipping async `event` broadcasts)
        for _ in 0..32 {
            let mut buf = String::new();
            let n = self
                .reader
                .read_line(&mut buf)
                .map_err(|e| format!("read QMP reply: {e}"))?;
            if n == 0 {
                return Err("QMP socket closed by QEMU".to_string());
            }
            let val: Value =
                serde_json::from_str(&buf).map_err(|e| format!("invalid QMP reply JSON: {e}"))?;
            if let Some(err_obj) = val.get("error") {
                let desc = err_obj
                    .get("desc")
                    .and_then(|d| d.as_str())
                    .unwrap_or("QMP error");
                return Err(desc.to_string());
            }
            if val.get("return").is_some() {
                return Ok(val);
            }
        }
        Err("QMP reply timeout (too many async events)".to_string())
    }

    pub fn query_status(&mut self) -> Result<String, String> {
        let resp = self.execute_value(&json!({ "execute": "query-status" }))?;
        Ok(resp
            .pointer("/return/status")
            .and_then(|s| s.as_str())
            .unwrap_or("unknown")
            .to_string())
    }

    pub fn query_cpus_fast(&mut self) -> Result<Vec<VcpuThreadMapping>, String> {
        let resp = self.execute_value(&json!({ "execute": "query-cpus-fast" }))?;
        let mut mappings = Vec::new();
        if let Some(arr) = resp.get("return").and_then(|r| r.as_array()) {
            for item in arr {
                let cpu_index = item.get("cpu-index").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                let host_tid = item.get("thread-id").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                if host_tid > 0 {
                    mappings.push(VcpuThreadMapping {
                        cpu_index,
                        host_tid,
                    });
                }
            }
        }
        Ok(mappings)
    }

    pub fn pause(&mut self) -> Result<(), String> {
        self.execute_value(&json!({ "execute": "stop" }))?;
        Ok(())
    }

    pub fn resume(&mut self) -> Result<(), String> {
        self.execute_value(&json!({ "execute": "cont" }))?;
        Ok(())
    }

    pub fn system_powerdown(&mut self) -> Result<(), String> {
        self.execute_value(&json!({ "execute": "system_powerdown" }))?;
        Ok(())
    }

    pub fn quit(&mut self) -> Result<(), String> {
        self.execute_value(&json!({ "execute": "quit" }))?;
        Ok(())
    }

    pub fn send_key(&mut self, qcode: &str) -> Result<(), String> {
        self.execute_value(&json!({
            "execute": "send-key",
            "arguments": {
                "keys": [{ "type": "qcode", "data": qcode }]
            }
        }))?;
        Ok(())
    }

    /// Captures a live guest framebuffer frame via QMP `screendump` into raw RGB8 pixels for Slint software rendering.
    pub fn screendump_ppm(&mut self, scratch_ppm: &Path) -> Result<PpmFrame, String> {
        self.execute_value(&json!({
            "execute": "screendump",
            "arguments": {
                "filename": scratch_ppm.display().to_string()
            }
        }))?;
        let data = fs::read(scratch_ppm).map_err(|e| format!("read screendump PPM: {e}"))?;
        let _ = fs::remove_file(scratch_ppm);
        parse_ppm_p6(&data)
    }
}

/// Direct QEMU Guest Agent (`org.qemu.guest_agent.0`) client for online `guest-fstrim`.
pub fn execute_qga_fstrim(qga_socket_path: &Path) -> Result<u64, String> {
    let mut stream = UnixStream::connect(qga_socket_path)
        .map_err(|e| format!("connect QGA {}: {e}", qga_socket_path.display()))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .map_err(|e| format!("set QGA timeout: {e}"))?;
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .map_err(|e| format!("set QGA write timeout: {e}"))?;

    let req = json!({
        "execute": "guest-fstrim",
        "arguments": { "minimum": 65536 }
    });
    let mut payload = serde_json::to_string(&req).unwrap();
    payload.push('\n');
    stream
        .write_all(payload.as_bytes())
        .map_err(|e| format!("write QGA fstrim: {e}"))?;
    stream.flush().map_err(|e| format!("flush QGA: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|e| format!("read QGA reply: {e}"))?;
    let val: Value = serde_json::from_str(&line).map_err(|e| format!("parse QGA JSON: {e}"))?;
    if let Some(err) = val.get("error") {
        return Err(err.to_string());
    }
    let mut total_trimmed = 0u64;
    if let Some(paths) = val.pointer("/return/paths").and_then(|p| p.as_array()) {
        for p in paths {
            total_trimmed += p.get("trimmed").and_then(|t| t.as_u64()).unwrap_or(0);
        }
    }
    Ok(total_trimmed)
}

/// Parses binary Netpbm `P6` (`width height maxval\n<RGB8...>`) produced by QEMU `screendump`.
pub fn parse_ppm_p6(bytes: &[u8]) -> Result<PpmFrame, String> {
    if bytes.len() < 11 || &bytes[0..2] != b"P6" {
        return Err("Invalid PPM P6 magic header".to_string());
    }
    let mut idx = 2usize;
    let mut tokens = Vec::with_capacity(3);

    while tokens.len() < 3 && idx < bytes.len() {
        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if idx < bytes.len() && bytes[idx] == b'#' {
            while idx < bytes.len() && bytes[idx] != b'\n' {
                idx += 1;
            }
            continue;
        }
        let start = idx;
        while idx < bytes.len() && !bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if idx > start {
            let tok = std::str::from_utf8(&bytes[start..idx])
                .map_err(|_| "Invalid ASCII in PPM header".to_string())?
                .parse::<u32>()
                .map_err(|_| "Invalid integer in PPM header".to_string())?;
            tokens.push(tok);
        }
    }

    if tokens.len() != 3 || idx >= bytes.len() {
        return Err("Truncated PPM P6 header".to_string());
    }
    // Skip the single whitespace delimiter byte following maxval (`255\n`)
    idx += 1;
    let width = tokens[0];
    let height = tokens[1];
    let expected_len = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(3);
    if bytes.len() < idx + expected_len {
        return Err("PPM pixel payload shorter than width * height * 3".to_string());
    }

    Ok(PpmFrame {
        width,
        height,
        rgb_bytes: bytes[idx..idx + expected_len].to_vec(),
    })
}
