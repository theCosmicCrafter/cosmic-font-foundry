use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use cosmic_foundry::compiler::{compile_ttf, import_ufo};
use cosmic_foundry::import::fork_font_file;
use cosmic_foundry::ingest::{import_svg_folder, triage_path, LicenseClass};
use cosmic_foundry::model::{compute_bbox, FontMetrics, FoundryProject, GlyphOutline};
use cosmic_foundry::outline_hash::find_outline_duplicates;
use cosmic_foundry::qa::{audit_project, autofix_project, QaReport, QaSeverity};
use cosmic_foundry::styles::{generate_style_variant, StyleVariantKind};
use cosmic_foundry::trace::{trace_glyph_sheet, TraceOptions};
use cosmic_foundry::typography::auto_space_project;
use cosmic_foundry::unlimited_svg::{
    base64_encode, extract_and_crop_svg, prepare_image_bytes, strip_canvas_background,
    stuck_in_loop, svg_safety_warnings,
};
use cosmic_foundry::vibe::search_fonts_by_vibe;
use serde_json::json;

const MAX_DIR_WALK_DEPTH: usize = 16;

fn print_global_help() {
    println!(
        "\
cosmic-foundry — headless Rust font foundry CLI

USAGE:
  cosmic-foundry <COMMAND> [OPTIONS]
  cosmic-foundry --help | -h

GLOBAL FLAGS:
  -h, --help    Show help (works globally or after a subcommand)
      --json    Emit structured JSON output

SUBCOMMANDS:
  trace-sheet <image_path> --cols <N> --rows <N> --chars <STR> --out <OUT.ttf> [--family <NAME>] [--threshold <0-255>]
      Trace a grid sprite sheet into glyphs, auto-space, and compile to TTF.

  svg-dir <dir> --out <OUT.ttf> [--family <NAME>] [--upm <1000>]
      Assemble a folder of SVG glyph files and compile to TTF.

  smart-trace <image_path> --out <OUT.svg> [--endpoint <URL>] [--preset <exact|drawing|photo>] [--seed <N>] [--keep-canvas] [--strip-bg] [--anti-loop] [--json]
      Vectorize a raster image into clean SVG via Unlimited-SVG (llama-swap or limn-engine).

  qa <font_or_ufo_path> [--json]
      Audit a .ttf/.otf font or UFO directory. Exits with code 2 if errors > 0.

  autofix <font_or_ufo_path> --out <OUT.ttf> [--json]
      Repair fixable QA issues and compile a clean TTF.

  style <font_or_ufo_path> --kind <bold|light|condensed|extended|small_caps|oblique|inline> [--amount <F64>] --out <OUT.ttf> [--json]
      Generate a parametric style variant and compile to TTF.

  dedup <dir_or_files...> [--json]
      Detect canonical outline-identical font duplicates across files/directories.

  triage <zip_or_dir_or_file> [--json]
      Scan a zip archive, directory, or font file for licenses, unsafe files, and duplicates.

  vibe <query> --dir <FONT_DIR> [--top <N>] [--json]
      Rank fonts in a directory against a natural-language typographic vibe query."
    );
}

fn print_subcommand_help(cmd: &str) -> bool {
    let text = match cmd {
        "trace-sheet" => {
            "\
USAGE:
  cosmic-foundry trace-sheet <image_path> --cols <N> --rows <N> --chars <STR> --out <OUT.ttf> [--family <NAME>] [--threshold <0-255>] [--json]"
        }
        "svg-dir" => {
            "\
USAGE:
  cosmic-foundry svg-dir <dir> --out <OUT.ttf> [--family <NAME>] [--upm <1000>] [--json]"
        }
        "smart-trace" => {
            "\
USAGE:
  cosmic-foundry smart-trace <image_path> --out <OUT.svg> [--endpoint http://127.0.0.1:8082] [--preset exact|drawing|photo] [--seed <N>] [--keep-canvas] [--strip-bg] [--anti-loop] [--json]"
        }
        "qa" => {
            "\
USAGE:
  cosmic-foundry qa <font_or_ufo_path> [--json]

Exits with code 2 when report.errors > 0."
        }
        "autofix" => {
            "\
USAGE:
  cosmic-foundry autofix <font_or_ufo_path> --out <OUT.ttf> [--json]"
        }
        "style" => {
            "\
USAGE:
  cosmic-foundry style <font_or_ufo_path> --kind <bold|light|condensed|extended|small_caps|oblique|inline> [--amount <F64>] --out <OUT.ttf> [--json]"
        }
        "dedup" => {
            "\
USAGE:
  cosmic-foundry dedup <dir_or_files...> [--json]"
        }
        "triage" => {
            "\
USAGE:
  cosmic-foundry triage <zip_or_dir_or_file> [--json]"
        }
        "vibe" => {
            "\
USAGE:
  cosmic-foundry vibe <query> --dir <FONT_DIR> [--top <N>] [--json]"
        }
        _ => return false,
    };
    println!("{text}");
    true
}

fn next_flag_value(args: &[String], idx: &mut usize, flag: &str) -> Result<String, String> {
    *idx += 1;
    args.get(*idx)
        .cloned()
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn write_output_bytes(out_path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create directory '{}': {e}", parent.display()))?;
    }
    fs::write(out_path, bytes).map_err(|e| format!("failed to write '{}': {e}", out_path.display()))
}

fn load_project(path: &Path, default_family: Option<&str>) -> Result<FoundryProject, String> {
    if !path.exists() {
        return Err(format!("path does not exist: '{}'", path.display()));
    }
    if path.is_dir() {
        import_ufo(path)
    } else {
        fork_font_file(path, default_family, 256)
    }
}

fn is_font_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("ttf") || e.eq_ignore_ascii_case("otf"))
}

fn collect_font_files_recursive(
    dir: &Path,
    depth: usize,
    out: &mut Vec<PathBuf>,
) -> Result<(), String> {
    if depth > MAX_DIR_WALK_DEPTH {
        return Ok(());
    }
    let entries = fs::read_dir(dir)
        .map_err(|e| format!("failed to read directory '{}': {e}", dir.display()))?;
    for entry_res in entries {
        let Ok(entry) = entry_res else {
            continue;
        };
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ft.is_dir() {
            collect_font_files_recursive(&path, depth + 1, out)?;
        } else if ft.is_file() && is_font_file(&path) {
            out.push(path);
        }
    }
    Ok(())
}

fn collect_font_files_from_inputs(inputs: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let mut paths = Vec::new();
    for input in inputs {
        let meta = fs::symlink_metadata(input)
            .map_err(|e| format!("failed to inspect '{}': {e}", input.display()))?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_font_files_recursive(input, 0, &mut paths)?;
        } else if meta.is_file() && is_font_file(input) {
            paths.push(input.clone());
        }
    }
    paths.sort();
    paths.dedup();
    Ok(paths)
}

fn format_qa_table(report: &QaReport) -> String {
    let mut lines = vec![format!(
        "QA Score: {}/100 | Errors: {} | Warnings: {} | Total Issues: {}",
        report.score,
        report.errors,
        report.warnings,
        report.issues.len()
    )];
    if !report.issues.is_empty() {
        lines.push(format!(
            "{:<8} {:<28} {:<10} {}",
            "SEVERITY", "CODE", "GLYPH", "MESSAGE"
        ));
        lines.push("-".repeat(78));
        for issue in &report.issues {
            let sev = match issue.severity {
                QaSeverity::Error => "ERROR",
                QaSeverity::Warn => "WARN",
                QaSeverity::Info => "INFO",
            };
            let glyph = issue.glyph_key.as_deref().unwrap_or("-");
            lines.push(format!(
                "{:<8} {:<28} {:<10} {}",
                sev, issue.code, glyph, issue.message
            ));
        }
    }
    lines.join("\n")
}

fn parse_style_kind(raw: &str) -> Result<StyleVariantKind, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "bold" => Ok(StyleVariantKind::Bold),
        "light" => Ok(StyleVariantKind::Light),
        "condensed" => Ok(StyleVariantKind::Condensed),
        "extended" => Ok(StyleVariantKind::Extended),
        "small_caps" | "small-caps" | "smallcaps" => Ok(StyleVariantKind::SmallCaps),
        "oblique" => Ok(StyleVariantKind::Oblique),
        "inline" => Ok(StyleVariantKind::Inline),
        other => Err(format!(
            "unknown style kind '{other}' (expected bold|light|condensed|extended|small_caps|oblique|inline)"
        )),
    }
}

fn license_label(class: &LicenseClass) -> &'static str {
    match class {
        LicenseClass::Ofl => "ofl",
        LicenseClass::Apache => "apache",
        LicenseClass::Mit => "mit",
        LicenseClass::PublicDomain => "public_domain",
        LicenseClass::PersonalOnly => "personal_only",
        LicenseClass::Commercial => "commercial",
        LicenseClass::Unknown => "unknown",
    }
}

fn cmd_trace_sheet(args: &[String], json_mode: bool) -> Result<ExitCode, String> {
    let mut image_path: Option<PathBuf> = None;
    let mut cols: Option<usize> = None;
    let mut rows: Option<usize> = None;
    let mut chars: Option<String> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut family = "Traced Font".to_string();
    let mut threshold: Option<u8> = None;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--cols" => {
                let val = next_flag_value(args, &mut i, "--cols")?;
                cols = Some(
                    val.parse::<usize>()
                        .map_err(|_| format!("invalid --cols value '{val}'"))?,
                );
            }
            "--rows" => {
                let val = next_flag_value(args, &mut i, "--rows")?;
                rows = Some(
                    val.parse::<usize>()
                        .map_err(|_| format!("invalid --rows value '{val}'"))?,
                );
            }
            "--chars" => {
                chars = Some(next_flag_value(args, &mut i, "--chars")?);
            }
            "--out" => {
                out_path = Some(PathBuf::from(next_flag_value(args, &mut i, "--out")?));
            }
            "--family" => {
                family = next_flag_value(args, &mut i, "--family")?;
            }
            "--threshold" => {
                let val = next_flag_value(args, &mut i, "--threshold")?;
                threshold = Some(
                    val.parse::<u8>()
                        .map_err(|_| format!("invalid --threshold (0-255) '{val}'"))?,
                );
            }
            flag if flag.starts_with('-') => {
                return Err(format!("unknown option '{flag}' for trace-sheet"));
            }
            pos => {
                if image_path.is_some() {
                    return Err(format!("unexpected positional argument '{pos}'"));
                }
                image_path = Some(PathBuf::from(pos));
            }
        }
        i += 1;
    }

    let image_path = image_path.ok_or("missing required <image_path>")?;
    let cols = cols.ok_or("missing required --cols <N>")?;
    let rows = rows.ok_or("missing required --rows <N>")?;
    let chars = chars.ok_or("missing required --chars <STR>")?;
    let out_path = out_path.ok_or("missing required --out <OUT.ttf>")?;

    let mut opts = TraceOptions::default();
    if let Some(t) = threshold {
        opts.threshold = t;
    }

    let bytes = fs::read(&image_path)
        .map_err(|e| format!("failed to read '{}': {e}", image_path.display()))?;
    let traced = trace_glyph_sheet(&bytes, cols, rows, &chars, &opts)?;
    if traced.is_empty() {
        return Err("no glyphs were traced from the sprite sheet".to_string());
    }

    let metrics = FontMetrics {
        upm: opts.upm,
        ascender: ((opts.upm as f64) * 0.80).round() as i16,
        descender: -(((opts.upm as f64) * 0.20).round() as i16),
        x_height: ((opts.upm as f64) * 0.52).round() as i16,
        cap_height: ((opts.upm as f64) * 0.72).round() as i16,
        line_gap: 0,
    };

    let mut glyphs = BTreeMap::new();
    for (key, contours) in traced {
        let Some(ch) = key.chars().next() else {
            continue;
        };
        let cp = ch as u32;
        let glyph_key = if cp == 0x20 { "space".to_string() } else { key };
        let glyph_name = if cp == 0x20 {
            "space".to_string()
        } else if ch.is_ascii_alphanumeric() {
            ch.to_string()
        } else {
            format!("uni{cp:04X}")
        };
        let bbox = compute_bbox(&contours);
        let advance_width = ((bbox[2] - bbox[0]).max(0.0) + (opts.upm as f64) * 0.12)
            .max((opts.upm as f64) * 0.25)
            .round() as i32;
        let lsb = bbox[0].round() as i32;
        glyphs.insert(
            glyph_key,
            GlyphOutline {
                codepoint: cp,
                name: glyph_name,
                advance_width,
                lsb,
                contours,
            },
        );
    }

    if !glyphs.values().any(|g| g.codepoint == 0x20) {
        glyphs.insert(
            "space".to_string(),
            GlyphOutline {
                codepoint: 0x20,
                name: "space".to_string(),
                advance_width: (metrics.upm as i32 / 3).max(200),
                lsb: 0,
                contours: Vec::new(),
            },
        );
    }

    let final_family = if family.trim().is_empty() {
        "Traced Font".to_string()
    } else {
        family.trim().to_string()
    };

    let mut project = FoundryProject {
        version: 3,
        family_name: final_family.clone(),
        style_name: "Regular".to_string(),
        designer: String::new(),
        license: String::new(),
        metrics,
        glyphs,
        kerning: Vec::new(),
        ligatures: Vec::new(),
        linked_metrics: Vec::new(),
        anchors: BTreeMap::new(),
    };

    let sidebearing = (project.metrics.upm as f64) * 0.06;
    let spaced = auto_space_project(&mut project, sidebearing);
    let compiled = compile_ttf(&project, true)?;
    write_output_bytes(&out_path, &compiled.ttf_bytes)?;

    if json_mode {
        let payload = json!({
            "family": final_family,
            "out": out_path.display().to_string(),
            "glyph_count": compiled.glyph_count,
            "spaced_glyphs": spaced,
            "total_contours": compiled.total_contours,
            "total_points": compiled.total_points,
            "bytes": compiled.ttf_bytes.len(),
        });
        let out = serde_json::to_string_pretty(&payload)
            .map_err(|e| format!("failed to serialize JSON: {e}"))?;
        println!("{out}");
    } else {
        println!(
            "Traced {} glyph(s) (spaced {}) -> {} ({} bytes)",
            compiled.glyph_count,
            spaced,
            out_path.display(),
            compiled.ttf_bytes.len()
        );
    }
    Ok(ExitCode::SUCCESS)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct HttpEndpoint {
    host: String,
    port: u16,
    base_path: String,
}

impl HttpEndpoint {
    fn host_header(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    fn path_for(&self, suffix: &str) -> String {
        let suffix = if suffix.starts_with('/') {
            suffix.to_string()
        } else {
            format!("/{suffix}")
        };
        if self.base_path.is_empty() {
            suffix
        } else {
            format!("{}{}", self.base_path, suffix)
        }
    }
}

fn parse_http_endpoint(raw: &str) -> Result<HttpEndpoint, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.starts_with("https://") {
        return Err(
            "https:// endpoints are not supported by headless smart-trace; use a local http:// endpoint (e.g. http://127.0.0.1:8082)".to_string(),
        );
    }
    let rest = trimmed
        .strip_prefix("http://")
        .ok_or_else(|| format!("invalid endpoint URL '{raw}': expected http://host:port"))?;
    let (authority, path_part) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return Err(format!("missing host in endpoint URL '{raw}'"));
    }
    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        let close_idx = after_open
            .find(']')
            .ok_or_else(|| format!("unclosed IPv6 host in '{raw}'"))?;
        let host = &after_open[..close_idx];
        let tail = &after_open[close_idx + 1..];
        let port = if tail.is_empty() {
            80
        } else if let Some(p_str) = tail.strip_prefix(':') {
            p_str
                .parse::<u16>()
                .map_err(|_| format!("invalid port '{p_str}' in '{raw}'"))?
        } else {
            return Err(format!("invalid host/port in '{raw}'"));
        };
        (host.to_string(), port)
    } else if let Some((h, p_str)) = authority.rsplit_once(':') {
        let port = p_str
            .parse::<u16>()
            .map_err(|_| format!("invalid port '{p_str}' in '{raw}'"))?;
        (h.to_string(), port)
    } else {
        (authority.to_string(), 80)
    };
    if host.is_empty() {
        return Err(format!("missing host in endpoint URL '{raw}'"));
    }
    let base_path = path_part.trim_end_matches('/').to_string();
    Ok(HttpEndpoint {
        host,
        port,
        base_path,
    })
}

struct ChunkedBodyReader<R> {
    inner: R,
    remaining_in_chunk: usize,
    done: bool,
}

impl<R: BufRead> ChunkedBodyReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            remaining_in_chunk: 0,
            done: false,
        }
    }

    fn consume_crlf(&mut self) -> std::io::Result<()> {
        let mut line = String::new();
        self.inner.read_line(&mut line)?;
        Ok(())
    }

    fn read_next_chunk_header(&mut self) -> std::io::Result<bool> {
        let mut line = String::new();
        loop {
            line.clear();
            let n = self.inner.read_line(&mut line)?;
            if n == 0 {
                self.done = true;
                return Ok(false);
            }
            let size_hex = line.split(';').next().unwrap_or("").trim();
            if size_hex.is_empty() {
                continue;
            }
            let size = usize::from_str_radix(size_hex, 16).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("invalid HTTP chunk size '{size_hex}'"),
                )
            })?;
            if size == 0 {
                // Drain optional trailers until blank line.
                loop {
                    line.clear();
                    if self.inner.read_line(&mut line)? == 0 || line == "\n" || line == "\r\n" {
                        break;
                    }
                }
                self.done = true;
                return Ok(false);
            }
            self.remaining_in_chunk = size;
            return Ok(true);
        }
    }
}

impl<R: BufRead> Read for ChunkedBodyReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.done || buf.is_empty() {
            return Ok(0);
        }
        if self.remaining_in_chunk == 0 && !self.read_next_chunk_header()? {
            return Ok(0);
        }
        let max_read = buf.len().min(self.remaining_in_chunk);
        let n = self.inner.read(&mut buf[..max_read])?;
        if n == 0 {
            self.done = true;
            return Ok(0);
        }
        self.remaining_in_chunk -= n;
        if self.remaining_in_chunk == 0 {
            self.consume_crlf()?;
        }
        Ok(n)
    }
}

fn connect_endpoint(endpoint: &HttpEndpoint, read_timeout_secs: u64) -> Result<TcpStream, String> {
    let addr_str = format!("{}:{}", endpoint.host, endpoint.port);
    let sock_addr = addr_str
        .to_socket_addrs()
        .map_err(|e| format!("failed to resolve '{addr_str}': {e}"))?
        .next()
        .ok_or_else(|| format!("no socket address found for '{addr_str}'"))?;
    let stream = TcpStream::connect_timeout(&sock_addr, Duration::from_secs(10))
        .map_err(|e| format!("failed to connect to http://{addr_str}: {e}"))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(read_timeout_secs)))
        .map_err(|e| format!("failed to set read timeout: {e}"))?;
    stream
        .set_write_timeout(Some(Duration::from_secs(30)))
        .map_err(|e| format!("failed to set write timeout: {e}"))?;
    Ok(stream)
}

fn send_http_request(
    endpoint: &HttpEndpoint,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    read_timeout_secs: u64,
) -> Result<(u16, bool, BufReader<TcpStream>), String> {
    let mut stream = connect_endpoint(endpoint, read_timeout_secs)?;
    let body_bytes = body.unwrap_or(&[]);
    let mut header = format!(
        "{method} {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nAccept: application/json, text/event-stream\r\n",
        endpoint.host_header()
    );
    if body.is_some() {
        header.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body_bytes.len()
        ));
    }
    header.push_str("\r\n");

    stream
        .write_all(header.as_bytes())
        .map_err(|e| format!("failed sending HTTP headers to {path}: {e}"))?;
    if !body_bytes.is_empty() {
        stream
            .write_all(body_bytes)
            .map_err(|e| format!("failed sending HTTP body to {path}: {e}"))?;
    }
    stream
        .flush()
        .map_err(|e| format!("failed flushing HTTP request to {path}: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    let n = reader
        .read_line(&mut status_line)
        .map_err(|e| format!("failed reading HTTP status from {path}: {e}"))?;
    if n == 0 {
        return Err(format!(
            "server closed connection reading status from {path}"
        ));
    }
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| format!("malformed HTTP status line: '{}'", status_line.trim()))?;

    let mut is_chunked = false;
    let mut line = String::new();
    loop {
        line.clear();
        let bytes = reader
            .read_line(&mut line)
            .map_err(|e| format!("failed reading HTTP headers from {path}: {e}"))?;
        if bytes == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("transfer-encoding")
                && value.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            }
        }
    }

    Ok((status, is_chunked, reader))
}

fn read_http_body_to_string(
    is_chunked: bool,
    mut reader: BufReader<TcpStream>,
) -> Result<String, String> {
    let mut buf = Vec::new();
    if is_chunked {
        ChunkedBodyReader::new(reader)
            .read_to_end(&mut buf)
            .map_err(|e| format!("failed reading chunked HTTP body: {e}"))?;
    } else {
        reader
            .read_to_end(&mut buf)
            .map_err(|e| format!("failed reading HTTP body: {e}"))?;
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn probe_svg_endpoint(endpoint: &HttpEndpoint) -> Result<(bool, String), String> {
    let default_marker = "<__media__>".to_string();
    let swap_props = endpoint.path_for("/upstream/unlimited-svg/props");
    let (status, chunked, reader) = send_http_request(endpoint, "GET", &swap_props, None, 30)?;
    let swap_body = read_http_body_to_string(chunked, reader)?;
    if status == 200 {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&swap_body) {
            let marker = val
                .get("media_marker")
                .and_then(|m| m.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or(default_marker);
            return Ok((true, marker));
        }
    }

    let direct_props = endpoint.path_for("/props");
    let (d_status, d_chunked, d_reader) =
        send_http_request(endpoint, "GET", &direct_props, None, 30)?;
    let direct_body = read_http_body_to_string(d_chunked, d_reader)?;
    if d_status == 200 {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&direct_body) {
            let marker = val
                .get("media_marker")
                .and_then(|m| m.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or(default_marker);
            return Ok((false, marker));
        }
    }

    Err(format!(
        "Unlimited-SVG backend not ready at http://{} (/upstream/unlimited-svg/props -> HTTP {}, /props -> HTTP {})",
        endpoint.host_header(),
        status,
        d_status
    ))
}

#[derive(Clone, Copy)]
struct SmartTracePreset {
    name: &'static str,
    temperature: f64,
    top_p: f64,
    top_k: i64,
    min_p: f64,
    repeat_penalty: f64,
    default_seed: i64,
}

fn parse_smart_trace_preset(name: &str) -> Result<SmartTracePreset, String> {
    match name.to_ascii_lowercase().as_str() {
        "exact" => Ok(SmartTracePreset {
            name: "exact",
            temperature: 0.0,
            top_p: 1.0,
            top_k: 1,
            min_p: 0.0,
            repeat_penalty: 1.0,
            default_seed: 42,
        }),
        "drawing" => Ok(SmartTracePreset {
            name: "drawing",
            temperature: 0.25,
            top_p: 0.90,
            top_k: 40,
            min_p: 0.05,
            repeat_penalty: 1.05,
            default_seed: -1,
        }),
        "photo" => Ok(SmartTracePreset {
            name: "photo",
            temperature: 0.40,
            top_p: 0.95,
            top_k: 60,
            min_p: 0.05,
            repeat_penalty: 1.05,
            default_seed: -1,
        }),
        other => Err(format!(
            "invalid --preset '{other}': expected exact, drawing, or photo"
        )),
    }
}

fn stream_sse_lines<R: BufRead, F: FnMut(&str) -> Result<bool, String>>(
    reader: &mut R,
    mut on_data: F,
) -> Result<(), String> {
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| format!("SSE stream read error: {e}"))?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if let Some(payload) = trimmed.strip_prefix("data:") {
            let data = payload.trim();
            if data == "[DONE]" {
                break;
            }
            if !data.is_empty() && !on_data(data)? {
                break;
            }
        }
    }
    Ok(())
}

fn same_target_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn cmd_smart_trace(args: &[String], json_mode: bool) -> Result<ExitCode, String> {
    let mut image_path: Option<PathBuf> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut endpoint_url = "http://127.0.0.1:8082".to_string();
    let mut preset_name = "exact".to_string();
    let mut seed_override: Option<i64> = None;
    let mut keep_canvas = false;
    let mut strip_bg = false;
    let mut anti_loop = false;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--out" => {
                out_path = Some(PathBuf::from(next_flag_value(args, &mut i, "--out")?));
            }
            "--endpoint" => {
                endpoint_url = next_flag_value(args, &mut i, "--endpoint")?;
            }
            "--preset" => {
                preset_name = next_flag_value(args, &mut i, "--preset")?;
            }
            "--seed" => {
                let val = next_flag_value(args, &mut i, "--seed")?;
                seed_override = Some(
                    val.parse::<i64>()
                        .map_err(|_| format!("invalid --seed integer '{val}'"))?,
                );
            }
            "--keep-canvas" => keep_canvas = true,
            "--strip-bg" => strip_bg = true,
            "--anti-loop" => anti_loop = true,
            flag if flag.starts_with('-') => {
                return Err(format!("unknown option '{flag}' for smart-trace"));
            }
            pos => {
                if image_path.is_some() {
                    return Err(format!("unexpected positional argument '{pos}'"));
                }
                image_path = Some(PathBuf::from(pos));
            }
        }
        i += 1;
    }

    let image_path = image_path.ok_or("missing required <image_path>")?;
    let out_path = out_path.ok_or("missing required --out <OUT.svg>")?;
    if same_target_file(&image_path, &out_path) {
        return Err(format!(
            "refusing to overwrite input image '{}'",
            out_path.display()
        ));
    }

    let preset = parse_smart_trace_preset(&preset_name)?;
    let endpoint = parse_http_endpoint(&endpoint_url)?;
    let raw_bytes = fs::read(&image_path)
        .map_err(|e| format!("failed to read '{}': {e}", image_path.display()))?;
    let prepared = prepare_image_bytes(&raw_bytes)?;

    let t0 = Instant::now();
    let (is_llama_swap, media_marker) = probe_svg_endpoint(&endpoint)?;
    let completion_path = if is_llama_swap {
        endpoint.path_for("/upstream/unlimited-svg/completion")
    } else {
        endpoint.path_for("/completion")
    };

    let payload = json!({
        "prompt": {
            "prompt_string": format!("{media_marker} SVG:"),
            "multimodal_data": [base64_encode(&prepared.png_bytes)],
        },
        "stream": true,
        "return_tokens": true,
        "cache_prompt": false,
        "n_predict": 30000,
        "temperature": preset.temperature,
        "top_p": preset.top_p,
        "top_k": preset.top_k,
        "min_p": preset.min_p,
        "repeat_penalty": preset.repeat_penalty,
        "seed": seed_override.unwrap_or(preset.default_seed),
    });
    let body_bytes = serde_json::to_vec(&payload)
        .map_err(|e| format!("failed to serialize request payload: {e}"))?;

    let (status, chunked, reader) =
        send_http_request(&endpoint, "POST", &completion_path, Some(&body_bytes), 300)?;
    if status != 200 {
        let err_body = read_http_body_to_string(chunked, reader)?;
        return Err(format!(
            "POST {completion_path} failed with HTTP {status}: {}",
            err_body.trim()
        ));
    }

    let mut raw_text = String::new();
    let mut token_ids: Vec<i64> = Vec::new();
    let mut tokens_generated: usize = 0;
    let mut loop_broken = false;

    let mut handle_event = |data: &str| -> Result<bool, String> {
        let val: serde_json::Value =
            serde_json::from_str(data).map_err(|e| format!("invalid JSON in SSE stream: {e}"))?;
        if let Some(err) = val.get("error") {
            return Err(format!("server error: {err}"));
        }
        if let Some(piece) = val.get("content").and_then(|c| c.as_str()) {
            raw_text.push_str(piece);
        }
        if let Some(arr) = val.get("tokens").and_then(|t| t.as_array()) {
            let chunk_tokens: Vec<i64> = arr.iter().filter_map(|x| x.as_i64()).collect();
            tokens_generated += chunk_tokens.len().max(1);
            token_ids.extend(chunk_tokens);
        } else if val
            .get("content")
            .and_then(|c| c.as_str())
            .is_some_and(|s| !s.is_empty())
        {
            tokens_generated += 1;
        }
        if let Some(predicted) = val.get("tokens_predicted").and_then(|v| v.as_u64()) {
            tokens_generated = predicted as usize;
        }
        if anti_loop && stuck_in_loop(&token_ids, 40, 20) {
            loop_broken = true;
            return Ok(false);
        }
        Ok(val.get("stop").and_then(|s| s.as_bool()) != Some(true))
    };

    if chunked {
        let mut sse_reader = BufReader::new(ChunkedBodyReader::new(reader));
        stream_sse_lines(&mut sse_reader, &mut handle_event)?;
    } else {
        let mut sse_reader = reader;
        stream_sse_lines(&mut sse_reader, &mut handle_event)?;
    }

    let (mut svg, is_complete) =
        extract_and_crop_svg(&raw_text, prepared.placed, prepared.orig_size, keep_canvas)?;
    let auto_closed = !is_complete;
    if strip_bg {
        svg = strip_canvas_background(&svg);
    }
    let warnings = svg_safety_warnings(&svg);
    write_output_bytes(&out_path, svg.as_bytes())?;

    let elapsed_secs = t0.elapsed().as_secs_f64();
    if json_mode {
        let out_payload = json!({
            "input": image_path.to_string_lossy(),
            "output": out_path.to_string_lossy(),
            "backend": if is_llama_swap { "llama-swap" } else { "limn-engine" },
            "endpoint": endpoint_url,
            "preset": preset.name,
            "orig_size": [prepared.orig_size.0, prepared.orig_size.1],
            "had_alpha": prepared.had_alpha,
            "tokens_generated": tokens_generated,
            "elapsed_secs": elapsed_secs,
            "auto_closed": auto_closed,
            "loop_broken": loop_broken,
            "bytes": svg.len(),
            "safety_warnings": warnings,
        });
        let out = serde_json::to_string_pretty(&out_payload)
            .map_err(|e| format!("failed to serialize JSON: {e}"))?;
        println!("{out}");
    } else {
        for warn in &warnings {
            eprintln!("warning: {warn}");
        }
        println!(
            "Smart-traced '{}' ({}x{}) -> '{}' ({} bytes, {} tok, {:.2}s, auto_closed={}, loop_broken={})",
            image_path.display(),
            prepared.orig_size.0,
            prepared.orig_size.1,
            out_path.display(),
            svg.len(),
            tokens_generated,
            elapsed_secs,
            auto_closed,
            loop_broken
        );
    }

    Ok(ExitCode::SUCCESS)
}

fn cmd_svg_dir(args: &[String], json_mode: bool) -> Result<ExitCode, String> {
    let mut dir: Option<PathBuf> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut family = "Imported SVG Font".to_string();
    let mut upm: u16 = 1000;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--out" => {
                out_path = Some(PathBuf::from(next_flag_value(args, &mut i, "--out")?));
            }
            "--family" => {
                family = next_flag_value(args, &mut i, "--family")?;
            }
            "--upm" => {
                let val = next_flag_value(args, &mut i, "--upm")?;
                upm = val
                    .parse::<u16>()
                    .map_err(|_| format!("invalid --upm value '{val}'"))?;
            }
            flag if flag.starts_with('-') => {
                return Err(format!("unknown option '{flag}' for svg-dir"));
            }
            pos => {
                if dir.is_some() {
                    return Err(format!("unexpected positional argument '{pos}'"));
                }
                dir = Some(PathBuf::from(pos));
            }
        }
        i += 1;
    }

    let dir = dir.ok_or("missing required <dir>")?;
    let out_path = out_path.ok_or("missing required --out <OUT.ttf>")?;

    let project = import_svg_folder(&dir, &family, upm)?;
    let compiled = compile_ttf(&project, true)?;
    write_output_bytes(&out_path, &compiled.ttf_bytes)?;

    if json_mode {
        let payload = json!({
            "family": project.family_name,
            "upm": project.metrics.upm,
            "out": out_path.display().to_string(),
            "glyph_count": compiled.glyph_count,
            "total_contours": compiled.total_contours,
            "total_points": compiled.total_points,
            "bytes": compiled.ttf_bytes.len(),
        });
        let out = serde_json::to_string_pretty(&payload)
            .map_err(|e| format!("failed to serialize JSON: {e}"))?;
        println!("{out}");
    } else {
        println!(
            "Compiled {} glyph(s) from '{}' -> {} ({} bytes)",
            compiled.glyph_count,
            dir.display(),
            out_path.display(),
            compiled.ttf_bytes.len()
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_qa(args: &[String], json_mode: bool) -> Result<ExitCode, String> {
    let mut target: Option<PathBuf> = None;

    for arg in args {
        if arg.starts_with('-') {
            return Err(format!("unknown option '{arg}' for qa"));
        }
        if target.is_some() {
            return Err(format!("unexpected positional argument '{arg}'"));
        }
        target = Some(PathBuf::from(arg));
    }

    let target = target.ok_or("missing required <font_or_ufo_path>")?;
    let project = load_project(&target, Some("Audit"))?;
    let report = audit_project(&project);

    if json_mode {
        let out = serde_json::to_string_pretty(&report)
            .map_err(|e| format!("failed to serialize QA report: {e}"))?;
        println!("{out}");
    } else {
        println!("{}", format_qa_table(&report));
    }

    if report.errors > 0 {
        Ok(ExitCode::from(2))
    } else {
        Ok(ExitCode::SUCCESS)
    }
}

fn cmd_autofix(args: &[String], json_mode: bool) -> Result<ExitCode, String> {
    let mut target: Option<PathBuf> = None;
    let mut out_path: Option<PathBuf> = None;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--out" => {
                out_path = Some(PathBuf::from(next_flag_value(args, &mut i, "--out")?));
            }
            flag if flag.starts_with('-') => {
                return Err(format!("unknown option '{flag}' for autofix"));
            }
            pos => {
                if target.is_some() {
                    return Err(format!("unexpected positional argument '{pos}'"));
                }
                target = Some(PathBuf::from(pos));
            }
        }
        i += 1;
    }

    let target = target.ok_or("missing required <font_or_ufo_path>")?;
    let out_path = out_path.ok_or("missing required --out <OUT.ttf>")?;

    let mut project = load_project(&target, None)?;
    let (fixed_count, report) = autofix_project(&mut project);
    let compiled = compile_ttf(&project, true)?;
    write_output_bytes(&out_path, &compiled.ttf_bytes)?;

    if json_mode {
        let payload = json!({
            "fixed_count": fixed_count,
            "out": out_path.display().to_string(),
            "glyph_count": compiled.glyph_count,
            "bytes": compiled.ttf_bytes.len(),
            "report": report,
        });
        let out = serde_json::to_string_pretty(&payload)
            .map_err(|e| format!("failed to serialize autofix report: {e}"))?;
        println!("{out}");
    } else {
        println!(
            "Applied {fixed_count} fix(es) -> {} ({} bytes)",
            out_path.display(),
            compiled.ttf_bytes.len()
        );
        println!("{}", format_qa_table(&report));
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_style(args: &[String], json_mode: bool) -> Result<ExitCode, String> {
    let mut target: Option<PathBuf> = None;
    let mut kind_raw: Option<String> = None;
    let mut amount: f64 = 0.0;
    let mut out_path: Option<PathBuf> = None;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--kind" => {
                kind_raw = Some(next_flag_value(args, &mut i, "--kind")?);
            }
            "--amount" => {
                let val = next_flag_value(args, &mut i, "--amount")?;
                amount = val
                    .parse::<f64>()
                    .map_err(|_| format!("invalid --amount value '{val}'"))?;
            }
            "--out" => {
                out_path = Some(PathBuf::from(next_flag_value(args, &mut i, "--out")?));
            }
            flag if flag.starts_with('-') => {
                return Err(format!("unknown option '{flag}' for style"));
            }
            pos => {
                if target.is_some() {
                    return Err(format!("unexpected positional argument '{pos}'"));
                }
                target = Some(PathBuf::from(pos));
            }
        }
        i += 1;
    }

    let target = target.ok_or("missing required <font_or_ufo_path>")?;
    let kind_raw = kind_raw.ok_or("missing required --kind <KIND>")?;
    let kind = parse_style_kind(&kind_raw)?;
    let out_path = out_path.ok_or("missing required --out <OUT.ttf>")?;

    let project = load_project(&target, None)?;
    let styled = generate_style_variant(&project, kind, amount);
    let compiled = compile_ttf(&styled, true)?;
    write_output_bytes(&out_path, &compiled.ttf_bytes)?;

    if json_mode {
        let payload = json!({
            "family": styled.family_name,
            "style": styled.style_name,
            "amount": amount,
            "out": out_path.display().to_string(),
            "glyph_count": compiled.glyph_count,
            "bytes": compiled.ttf_bytes.len(),
        });
        let out = serde_json::to_string_pretty(&payload)
            .map_err(|e| format!("failed to serialize style result: {e}"))?;
        println!("{out}");
    } else {
        println!(
            "Generated {} {} ({} glyph(s)) -> {} ({} bytes)",
            styled.family_name,
            styled.style_name,
            compiled.glyph_count,
            out_path.display(),
            compiled.ttf_bytes.len()
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_dedup(args: &[String], json_mode: bool) -> Result<ExitCode, String> {
    let mut inputs = Vec::new();
    for arg in args {
        if arg.starts_with('-') {
            return Err(format!("unknown option '{arg}' for dedup"));
        }
        inputs.push(PathBuf::from(arg));
    }

    if inputs.is_empty() {
        return Err("missing required <dir_or_files...>".to_string());
    }

    let font_paths = collect_font_files_from_inputs(&inputs)?;
    let groups = find_outline_duplicates(&font_paths);

    if json_mode {
        let payload = json!({
            "scanned_files": font_paths.len(),
            "group_count": groups.len(),
            "groups": groups,
        });
        let out = serde_json::to_string_pretty(&payload)
            .map_err(|e| format!("failed to serialize dedup report: {e}"))?;
        println!("{out}");
    } else if groups.is_empty() {
        println!(
            "Scanned {} font file(s): no outline duplicates found.",
            font_paths.len()
        );
    } else {
        println!(
            "Scanned {} font file(s): found {} duplicate group(s):",
            font_paths.len(),
            groups.len()
        );
        for (idx, group) in groups.iter().enumerate() {
            println!(
                "  Group {} [digest={}, glyphs_hashed={}]:",
                idx + 1,
                group.digest,
                group.glyphs_hashed
            );
            for file in &group.files {
                println!("    - {} ({})", file.path, file.family_hint);
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_triage(args: &[String], json_mode: bool) -> Result<ExitCode, String> {
    let mut target: Option<PathBuf> = None;
    for arg in args {
        if arg.starts_with('-') {
            return Err(format!("unknown option '{arg}' for triage"));
        }
        if target.is_some() {
            return Err(format!("unexpected positional argument '{arg}'"));
        }
        target = Some(PathBuf::from(arg));
    }

    let target = target.ok_or("missing required <zip_or_dir_or_file>")?;
    let report = triage_path(&target)?;

    let mut breakdown: BTreeMap<&'static str, usize> = BTreeMap::new();
    for font in &report.fonts {
        let label = license_label(&font.license_class);
        *breakdown.entry(label).or_insert(0) += 1;
    }

    if json_mode {
        let payload = json!({
            "scanned_files": report.scanned_files,
            "rejected_unsafe": report.rejected_unsafe,
            "duplicate_count": report.duplicate_count,
            "license_breakdown": breakdown,
            "fonts": report.fonts,
        });
        let out = serde_json::to_string_pretty(&payload)
            .map_err(|e| format!("failed to serialize triage report: {e}"))?;
        println!("{out}");
    } else {
        println!(
            "Triage Summary: scanned={} fonts={} duplicates={} rejected_unsafe={}",
            report.scanned_files,
            report.fonts.len(),
            report.duplicate_count,
            report.rejected_unsafe
        );
        if !breakdown.is_empty() {
            println!("License Breakdown:");
            for (lic, count) in &breakdown {
                println!("  {lic:<16} {count}");
            }
        }
        for font in &report.fonts {
            let dup_tag = if font.is_duplicate { " [DUP]" } else { "" };
            println!(
                "  - {} | {} {} | {}{}",
                font.source_entry,
                font.family,
                font.subfamily,
                license_label(&font.license_class),
                dup_tag
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_vibe(args: &[String], json_mode: bool) -> Result<ExitCode, String> {
    let mut query_parts = Vec::new();
    let mut dir: Option<PathBuf> = None;
    let mut top_k: usize = 10;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--dir" => {
                dir = Some(PathBuf::from(next_flag_value(args, &mut i, "--dir")?));
            }
            "--top" => {
                let val = next_flag_value(args, &mut i, "--top")?;
                top_k = val
                    .parse::<usize>()
                    .map_err(|_| format!("invalid --top value '{val}'"))?;
            }
            flag if flag.starts_with('-') => {
                return Err(format!("unknown option '{flag}' for vibe"));
            }
            pos => {
                query_parts.push(pos.to_string());
            }
        }
        i += 1;
    }

    if query_parts.is_empty() {
        return Err("missing required <query>".to_string());
    }
    let query = query_parts.join(" ");
    let dir = dir.ok_or("missing required --dir <FONT_DIR>")?;
    if !dir.is_dir() {
        return Err(format!("not a directory: '{}'", dir.display()));
    }

    let mut font_paths = Vec::new();
    collect_font_files_recursive(&dir, 0, &mut font_paths)?;
    font_paths.sort();

    let candidates: Vec<(String, String, String)> = font_paths
        .iter()
        .map(|p| {
            let stem = p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("font")
                .to_string();
            let category_hint = p
                .strip_prefix(&dir)
                .ok()
                .and_then(|rel| rel.parent())
                .and_then(|par| par.file_name())
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();
            (stem, p.to_string_lossy().into_owned(), category_hint)
        })
        .collect();

    let hits = search_fonts_by_vibe(&query, &candidates, top_k);

    if json_mode {
        let payload = json!({
            "query": query,
            "scanned_files": candidates.len(),
            "hits": hits,
        });
        let out = serde_json::to_string_pretty(&payload)
            .map_err(|e| format!("failed to serialize vibe hits: {e}"))?;
        println!("{out}");
    } else if hits.is_empty() {
        println!(
            "No matching fonts found in '{}' for query \"{query}\".",
            dir.display()
        );
    } else {
        println!(
            "Vibe search \"{query}\" ({} candidate(s)):",
            candidates.len()
        );
        for (rank, hit) in hits.iter().enumerate() {
            let traits = if hit.matched_traits.is_empty() {
                "-".to_string()
            } else {
                hit.matched_traits.join(", ")
            };
            println!(
                "  #{:<2} {:<24} score={:5.1} | w={:.2} width={:.2} contrast={:.2} slant={:.2} serif={:.2} mono={:.2} | traits: {}",
                rank + 1,
                hit.family,
                hit.score,
                hit.dna.weight,
                hit.dna.width,
                hit.dna.contrast,
                hit.dna.slant,
                hit.dna.serifness,
                hit.dna.monospace,
                traits
            );
            println!("      path: {}", hit.path);
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn run(raw_args: Vec<String>) -> Result<ExitCode, String> {
    let mut json_mode = false;
    let mut help_requested = false;
    let mut filtered = Vec::with_capacity(raw_args.len());

    for arg in raw_args {
        match arg.as_str() {
            "-h" | "--help" => help_requested = true,
            "--json" => json_mode = true,
            _ => filtered.push(arg),
        }
    }

    if filtered.is_empty() {
        print_global_help();
        return if help_requested {
            Ok(ExitCode::SUCCESS)
        } else {
            Ok(ExitCode::from(1))
        };
    }

    let cmd = filtered[0].as_str();
    let rest = &filtered[1..];

    if help_requested {
        if !print_subcommand_help(cmd) {
            print_global_help();
        }
        return Ok(ExitCode::SUCCESS);
    }

    match cmd {
        "trace-sheet" => cmd_trace_sheet(rest, json_mode),
        "svg-dir" => cmd_svg_dir(rest, json_mode),
        "smart-trace" => cmd_smart_trace(rest, json_mode),
        "qa" => cmd_qa(rest, json_mode),
        "autofix" => cmd_autofix(rest, json_mode),
        "style" => cmd_style(rest, json_mode),
        "dedup" => cmd_dedup(rest, json_mode),
        "triage" => cmd_triage(rest, json_mode),
        "vibe" => cmd_vibe(rest, json_mode),
        "help" => {
            if let Some(sub) = rest.first() {
                if !print_subcommand_help(sub) {
                    print_global_help();
                }
            } else {
                print_global_help();
            }
            Ok(ExitCode::SUCCESS)
        }
        other => Err(format!(
            "unknown subcommand '{other}'. Run `cosmic-foundry --help` for usage."
        )),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(args) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn parse_http_endpoint_handles_prefix_and_rejects_https() {
        let ep = parse_http_endpoint("http://127.0.0.1:8082/proxy/").expect("valid http URL");
        assert_eq!(ep.host, "127.0.0.1");
        assert_eq!(ep.port, 8082);
        assert_eq!(ep.base_path, "/proxy");
        assert_eq!(ep.path_for("/completion"), "/proxy/completion");

        let bare = parse_http_endpoint("http://localhost:17421").expect("bare host:port");
        assert_eq!(bare.port, 17421);
        assert_eq!(bare.path_for("/props"), "/props");

        let https_err = parse_http_endpoint("https://127.0.0.1:8082").unwrap_err();
        assert!(https_err.contains("https://"));
    }

    #[test]
    fn chunked_body_reader_decodes_multi_chunk_payload() {
        let wire = b"5\r\nhello\r\n6;ext=1\r\n world\r\n0\r\nX-Trailer: ok\r\n\r\n";
        let mut reader = ChunkedBodyReader::new(Cursor::new(&wire[..]));
        let mut out = String::new();
        reader.read_to_string(&mut out).expect("chunk decode");
        assert_eq!(out, "hello world");
    }

    #[test]
    fn smart_trace_preset_rejects_unknown_name() {
        assert!(parse_smart_trace_preset("exact").is_ok());
        assert!(parse_smart_trace_preset("drawing").is_ok());
        assert!(parse_smart_trace_preset("photo").is_ok());
        assert!(parse_smart_trace_preset("bogus").is_err());
    }
}
