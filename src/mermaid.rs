//! Self-contained Mermaid rendering and terminal image preparation.
//!
//! Merman parses and lays out supported diagrams in this process. SVGs are
//! rasterized locally with resvg. No Node.js, Chromium, network renderer, or
//! subprocess is used in production; unsupported diagrams retain their source.

use std::collections::{HashMap, HashSet, VecDeque};
#[cfg(test)]
use std::io::{Read, Write};
#[cfg(test)]
use std::path::PathBuf;
#[cfg(test)]
use std::process::{Command, Stdio};
use std::sync::mpsc;
#[cfg(test)]
use std::time::{Duration, Instant};

use image::{load_from_memory, DynamicImage};
use ratatui::layout::Rect;
use ratatui_image::picker::{Picker, ProtocolType};
use ratatui_image::protocol::StatefulProtocol;
use ratatui_image::{Resize, ResizeEncodeRender};

const MAX_SOURCE_BYTES: usize = 128 * 1024;
const MAX_SVG_BYTES: usize = 8 * 1024 * 1024;
const MAX_DIMENSION: u32 = 4096;
#[cfg(test)]
const RENDER_TIMEOUT: Duration = Duration::from_secs(15);
#[cfg(test)]
const EDITOR_BACKGROUND: &str = "#121c27";
#[cfg(test)]
const COMMAND_ENV: &str = "KRAMLI_MERMAID_CLI";
#[cfg(test)]
const PUPPETEER_ENV: &str = "KRAMLI_MERMAID_PUPPETEER_CONFIG";
#[cfg(test)]
const CHROME_ENV: &str = "KRAMLI_MERMAID_CHROME";
#[cfg(test)]
const CONFIG_ENV: &str = "KRAMLI_MERMAID_CONFIG";

pub(crate) fn looks_like_mermaid(source: &str) -> bool {
    let source = source.trim_start();
    [
        "graph ",
        "graph\n",
        "flowchart ",
        "flowchart\n",
        "sequenceDiagram",
        "classDiagram",
        "stateDiagram",
        "erDiagram",
        "gantt",
        "pie",
        "mindmap",
        "timeline",
    ]
    .iter()
    .any(|prefix| source.starts_with(prefix))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MermaidRange {
    pub(crate) start_row: usize,
    pub(crate) end_row: usize,
    pub(crate) source: String,
}

pub(crate) fn mermaid_ranges(lines: &[crate::note::QuillLine]) -> Vec<MermaidRange> {
    let mut ranges = Vec::new();
    let mut source = String::default();
    let mut source_row = 0;
    let mut first_mermaid_row = None;
    for (row, line) in lines.iter().enumerate() {
        if line.block == crate::note::QuillBlockStyle::Code && !line.opaque {
            if source.is_empty() {
                source_row = row;
            }
            source.push_str(
                &line
                    .runs
                    .iter()
                    .map(|run| run.text.as_str())
                    .collect::<String>(),
            );
            source.push('\n');
            if looks_like_mermaid(&source) && first_mermaid_row.is_none() {
                first_mermaid_row = Some(source_row);
            }
        } else if !source.is_empty() {
            if looks_like_mermaid(&source) {
                ranges.push(MermaidRange {
                    start_row: first_mermaid_row.unwrap_or(source_row),
                    end_row: row,
                    source: source.clone(),
                });
            }
            source.clear();
            first_mermaid_row = None;
        }
    }
    if !source.is_empty() && looks_like_mermaid(&source) {
        ranges.push(MermaidRange {
            start_row: first_mermaid_row.unwrap_or(source_row),
            end_row: lines.len(),
            source,
        });
    }
    ranges
}

struct MermaidRequest {
    source: String,
    area: Rect,
    picker: Picker,
    protocol: Option<StatefulProtocol>,
}

struct MermaidResult {
    source: String,
    area: Rect,
    result: Result<StatefulProtocol, String>,
}

/// Owns rendering jobs and ready-to-draw protocols. Blocking process and image
/// work happens on its worker thread, never in Ratatui's draw closure.
pub(crate) struct MermaidRenderer {
    requests: mpsc::Sender<MermaidRequest>,
    results: mpsc::Receiver<MermaidResult>,
    dirty: std::sync::Arc<std::sync::atomic::AtomicBool>,
    images: HashMap<String, StatefulProtocol>,
    encoded_areas: HashMap<String, Rect>,
    failed: HashSet<String>,
    pending: HashMap<String, Rect>,
    recent: VecDeque<String>,
    owner: Option<u64>,
}

const MAX_CACHED_IMAGES: usize = 8;

impl Default for MermaidRenderer {
    fn default() -> Self {
        let (request_tx, request_rx) = mpsc::channel::<MermaidRequest>();
        let (result_tx, result_rx) = mpsc::channel::<MermaidResult>();
        let dirty = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_dirty = std::sync::Arc::clone(&dirty);
        std::thread::Builder::new()
            .name("kramli-mermaid".to_string())
            .spawn(move || {
                while let Ok(request) = request_rx.recv() {
                    let MermaidRequest {
                        source,
                        area,
                        picker,
                        protocol,
                    } = request;
                    let result = render_request(&source, area, &picker, protocol);
                    if result_tx
                        .send(MermaidResult {
                            source,
                            area,
                            result,
                        })
                        .is_err()
                    {
                        break;
                    }
                    worker_dirty.store(true, std::sync::atomic::Ordering::Release);
                }
            })
            .expect("Mermaid worker thread should start");
        Self {
            requests: request_tx,
            results: result_rx,
            dirty,
            images: HashMap::new(),
            encoded_areas: HashMap::new(),
            failed: HashSet::new(),
            pending: HashMap::new(),
            recent: VecDeque::new(),
            owner: None,
        }
    }
}

fn render_request(
    source: &str,
    area: Rect,
    picker: &Picker,
    protocol: Option<StatefulProtocol>,
) -> Result<StatefulProtocol, String> {
    let mut protocol = match protocol {
        Some(protocol) => protocol,
        None => {
            let svg = render_with_merman(source)?;
            let image = rasterize_svg(&svg)?;
            picker.new_resize_protocol(image)
        }
    };
    let resize = Resize::Fit(None);
    let mut size = protocol.size_for(resize.clone(), area.into());
    if picker.protocol_type() == ProtocolType::Halfblocks {
        size.width = size.width.saturating_mul(2).min(area.width);
        protocol.resize_encode(&Resize::Scale(None), size);
    } else {
        protocol.resize_encode(&resize, size);
    }
    if let Some(result) = protocol.last_encoding_result() {
        result.map_err(|error| error.to_string())?;
    }
    Ok(protocol)
}

impl MermaidRenderer {
    pub(crate) fn set_owner(&mut self, owner: Option<u64>) {
        if self.owner == owner {
            return;
        }
        self.owner = owner;
        self.pending.clear();
        self.images.clear();
        self.encoded_areas.clear();
        self.failed.clear();
        self.recent.clear();
        while self.results.try_recv().is_ok() {}
    }

    fn remember(&mut self, source: &str) {
        self.recent.retain(|recent| recent != source);
        self.recent.push_back(source.to_string());
        while self.recent.len() > MAX_CACHED_IMAGES {
            let Some(oldest) = self.recent.pop_front() else {
                break;
            };
            if self.pending.contains_key(&oldest) {
                self.recent.push_back(oldest);
                if self
                    .recent
                    .iter()
                    .all(|source| self.pending.contains_key(source))
                {
                    break;
                }
                continue;
            }
            self.images.remove(&oldest);
            self.encoded_areas.remove(&oldest);
            self.failed.remove(&oldest);
        }
    }

    /// Move completed worker results into the UI-owned cache.
    pub(crate) fn refresh(&mut self) {
        while let Ok(completed) = self.results.try_recv() {
            if !self.pending.contains_key(&completed.source) {
                continue;
            }
            self.pending.remove(&completed.source);
            self.remember(&completed.source);
            match completed.result {
                Ok(protocol) => {
                    self.failed.remove(&completed.source);
                    self.encoded_areas
                        .insert(completed.source.clone(), completed.area);
                    self.images.insert(completed.source, protocol);
                }
                Err(_) => {
                    self.images.remove(&completed.source);
                    self.encoded_areas.remove(&completed.source);
                    self.failed.insert(completed.source);
                }
            }
        }
    }

    /// Return an already encoded image, or schedule work and retain the source
    /// fallback until a later redraw. `Picker` is cheap to clone and carries
    /// the terminal protocol and font geometry needed by the worker.
    pub(crate) fn image(
        &mut self,
        source: &str,
        picker: &Picker,
        area: Rect,
    ) -> Option<&mut StatefulProtocol> {
        self.refresh();
        if area.width == 0
            || area.height == 0
            || source.len() > MAX_SOURCE_BYTES
            || self.failed.contains(source)
        {
            return None;
        }
        if self.pending.contains_key(source) {
            return None;
        }
        if !self.images.contains_key(source)
            && !self.pending.is_empty()
            && self.recent.len() >= MAX_CACHED_IMAGES
        {
            return None;
        }
        if self.encoded_areas.get(source) == Some(&area) {
            self.remember(source);
            return self.images.get_mut(source);
        }

        let protocol = self.images.remove(source);
        self.encoded_areas.remove(source);
        let request = MermaidRequest {
            source: source.to_string(),
            area,
            picker: picker.clone(),
            protocol,
        };
        if self.requests.send(request).is_err() {
            self.failed.insert(source.to_string());
            return None;
        }
        self.pending.insert(source.to_string(), area);
        self.remember(source);
        None
    }

    #[cfg(test)]
    pub(crate) fn failed(&self, source: &str) -> bool {
        self.failed.contains(source)
    }

    pub(crate) fn needs_redraw(&mut self) -> bool {
        self.dirty.swap(false, std::sync::atomic::Ordering::AcqRel) || !self.pending.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn wait_for_completion(&mut self) {
        let completed = self
            .results
            .recv_timeout(Duration::from_secs(18))
            .expect("Mermaid worker should finish before the test timeout");
        match completed.result {
            Ok(protocol) => {
                self.pending.remove(&completed.source);
                self.encoded_areas
                    .insert(completed.source.clone(), completed.area);
                self.images.insert(completed.source, protocol);
            }
            Err(_) => {
                self.pending.remove(&completed.source);
                self.failed.insert(completed.source);
            }
        }
    }
}

/// Render through a caller-provided executable for deterministic integration tests.
#[cfg(test)]
pub(crate) fn render_with_executable(
    executable: &std::path::Path,
    source: &str,
) -> Result<Vec<u8>, String> {
    if source.trim().is_empty() || source.len() > MAX_SOURCE_BYTES {
        return Err("empty or oversized Mermaid source".to_string());
    }
    if executable.is_absolute() && !executable.is_file() {
        return Err(format!("Mermaid CLI not found: {}", executable.display()));
    }
    if executable.is_absolute() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if !std::fs::metadata(executable)
                .map(|metadata| metadata.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
            {
                return Err(format!(
                    "Mermaid CLI is not executable: {}",
                    executable.display()
                ));
            }
        }
    }
    let mut command = Command::new(executable);
    command
        .args([
            "--quiet",
            "--input",
            "-",
            "--output",
            "-",
            "--theme",
            "dark",
            "--backgroundColor",
            EDITOR_BACKGROUND,
        ])
        .args(mermaid_config_arguments()?)
        .args(puppeteer_arguments()?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn().map_err(|error| error.to_string())?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or("Mermaid CLI stdin is unavailable")?;
    let source_bytes = source.as_bytes().to_vec();
    let (input_tx, input_rx) = mpsc::channel();
    let input = std::thread::spawn(move || {
        let result = stdin.write_all(&source_bytes);
        // Closing stdin here signals the end of the Mermaid source.
        let _ = input_tx.send(result);
    });
    let stdout = read_bounded(
        child
            .stdout
            .take()
            .ok_or("Mermaid CLI stdout is unavailable")?,
        (MAX_SVG_BYTES + 1) as u64,
    );
    let stderr = read_bounded(
        child
            .stderr
            .take()
            .ok_or("Mermaid CLI stderr is unavailable")?,
        64 * 1024 + 1,
    );

    let deadline = Instant::now() + RENDER_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => {
                terminate_process_tree(&mut child);
                let _ = child.wait();
                let _ = input.join();
                let _ = stdout.join();
                let _ = stderr.join();
                return Err(error.to_string());
            }
        }
        if Instant::now() >= deadline {
            terminate_process_tree(&mut child);
            let _ = child.wait();
            let _ = input.join();
            let _ = stdout.join();
            let _ = stderr.join();
            return Err("Mermaid rendering timed out".to_string());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if input_rx.recv_timeout(RENDER_TIMEOUT).is_err() {
        terminate_process_tree(&mut child);
        let _ = child.wait();
        let _ = stdout.join();
        let _ = stderr.join();
        let _ = input.join();
        return Err("could not send Mermaid source".to_string());
    }
    let _ = input.join();
    let (output, stderr_output) =
        if let (Ok(Ok(output)), Ok(Ok(error_output))) = (stdout.join(), stderr.join()) {
            (output, error_output)
        } else {
            terminate_process_tree(&mut child);
            let _ = child.wait();
            return Err("could not read Mermaid output".to_string());
        };
    if output.len() > MAX_SVG_BYTES || stderr_output.len() > 64 * 1024 {
        return Err("Mermaid output is too large".to_string());
    }
    if !status.success() {
        return Err(String::from_utf8_lossy(&stderr_output)
            .lines()
            .take(3)
            .collect::<Vec<_>>()
            .join(" "));
    }
    let start = output
        .windows(4)
        .position(|bytes| bytes == b"<svg")
        .ok_or("Mermaid CLI returned no SVG")?;
    if output.len() - start > MAX_SVG_BYTES {
        return Err("Mermaid SVG is too large".to_string());
    }
    Ok(output[start..].to_vec())
}

#[cfg(test)]
fn read_bounded(
    reader: impl Read + Send + 'static,
    limit: u64,
) -> std::thread::JoinHandle<std::io::Result<Vec<u8>>> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        reader.take(limit).read_to_end(&mut bytes)?;
        Ok(bytes)
    })
}

#[cfg(test)]
fn terminate_process_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        extern "C" {
            fn kill(pid: i32, signal: i32) -> i32;
        }
        // The child leads a new process group. Signal it without spawning a
        // helper process, which could itself delay timeout cleanup.
        unsafe { kill(-(child.id() as i32), 9) };
    }
    let _ = child.kill();
}

fn render_with_merman(source: &str) -> Result<Vec<u8>, String> {
    if source.trim().is_empty() || source.len() > MAX_SOURCE_BYTES {
        return Err("empty or oversized Mermaid source".to_string());
    }
    let output = merman::Renderer::builder()
        .with_theme_preset(
            merman::theme::BuiltinPreset::Studio,
            Some(merman::theme::Appearance::Dark),
        )
        .with_auto_output_profile()
        .build()
        .map_err(|error| error.to_string())?
        .render_svg(source)
        .map_err(|error| error.to_string())?;
    let svg = output.svg().as_bytes().to_vec();
    // Validate the actual SVG and dimensions through the same resvg path used
    // for terminal images. Unsupported or oversized diagrams stay as source.
    let _ = rasterize_svg(&svg)?;
    Ok(svg)
}

#[cfg(test)]
fn mermaid_executable() -> PathBuf {
    std::env::var_os(COMMAND_ENV).map_or_else(|| PathBuf::from("mmdc"), PathBuf::from)
}

#[cfg(test)]
fn mermaid_config_arguments() -> Result<Vec<String>, String> {
    if let Some(path) = std::env::var_os(CONFIG_ENV) {
        return Ok(vec![
            "--configFile".into(),
            path.to_string_lossy().into_owned(),
        ]);
    }
    let root = std::env::temp_dir().join(format!("kramli-mermaid-{}", std::process::id()));
    std::fs::create_dir_all(&root).map_err(|error| error.to_string())?;
    let path = root.join("config.json");
    std::fs::write(
        &path,
        concat!(
            "{\"htmlLabels\":false,\"flowchart\":{\"htmlLabels\":false},",
            "\"themeVariables\":{",
            "\"background\":\"#121c27\",\"primaryColor\":\"#203e5a\",",
            "\"mainBkg\":\"#203e5a\",\"primaryTextColor\":\"#ebf0f5\",",
            "\"primaryBorderColor\":\"#7ec8ff\",\"nodeBorder\":\"#7ec8ff\",",
            "\"lineColor\":\"#7ec8ff\",\"textColor\":\"#ebf0f5\"}}\n"
        ),
    )
    .map_err(|error| error.to_string())?;
    Ok(vec![
        "--configFile".into(),
        path.to_string_lossy().into_owned(),
    ])
}

#[cfg(test)]
fn puppeteer_arguments() -> Result<Vec<String>, String> {
    if let Some(path) = std::env::var_os(PUPPETEER_ENV) {
        return Ok(vec![
            "--puppeteerConfigFile".to_string(),
            path.to_string_lossy().into_owned(),
        ]);
    }
    let executable =
        chrome_executable().ok_or("no local Chromium browser found; set KRAMLI_MERMAID_CHROME")?;
    let root = std::env::temp_dir().join(format!("kramli-mermaid-{}", std::process::id()));
    let path = root.join("puppeteer.json");
    std::fs::create_dir_all(&root).map_err(|error| error.to_string())?;
    let config = format!(
        "{{\"executablePath\":{},\"args\":[\"--disable-dev-shm-usage\",\"--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE localhost\"]}}\n",
        serde_json::to_string(&executable.to_string_lossy()).unwrap_or_default()
    );
    std::fs::write(&path, config).map_err(|error| error.to_string())?;
    Ok(vec![
        "--puppeteerConfigFile".to_string(),
        path.to_string_lossy().into_owned(),
    ])
}

#[cfg(test)]
fn chrome_executable() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(CHROME_ENV).map(PathBuf::from) {
        return path.is_file().then_some(path);
    }
    if cfg!(target_os = "macos") {
        return [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        ]
        .iter()
        .map(PathBuf::from)
        .find(|candidate| candidate.is_file());
    }
    if cfg!(target_os = "windows") {
        let roots = ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"];
        let suffixes = [
            "Google/Chrome/Application/chrome.exe",
            "Chromium/Application/chrome.exe",
            "Microsoft/Edge/Application/msedge.exe",
        ];
        for root in roots.iter().filter_map(std::env::var_os) {
            for suffix in suffixes {
                let candidate = PathBuf::from(&root).join(suffix);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    [
        "chromium",
        "chromium-browser",
        "google-chrome",
        "google-chrome-stable",
        "chrome",
        "msedge",
    ]
    .iter()
    .find_map(|name| executable_in_path(name))
}

#[cfg(test)]
fn executable_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for directory in std::env::split_paths(&path) {
        let candidate = directory.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        if let Some(extensions) = std::env::var_os("PATHEXT") {
            for extension in extensions.to_string_lossy().split(';') {
                let candidate = directory.join(format!("{name}{extension}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

static RESVG_OPTIONS: std::sync::LazyLock<resvg::usvg::Options> = std::sync::LazyLock::new(|| {
    let mut options = resvg::usvg::Options::default();
    options.image_href_resolver.resolve_string = Box::new(|_, _| None);
    options.fontdb_mut().load_system_fonts();
    options
});

fn rasterize_svg(svg: &[u8]) -> Result<DynamicImage, String> {
    if svg.len() > MAX_SVG_BYTES {
        return Err("Mermaid SVG is too large".to_string());
    }
    let tree =
        resvg::usvg::Tree::from_data(svg, &RESVG_OPTIONS).map_err(|error| error.to_string())?;
    let size = tree.size();
    let (width, height) = (size.width().ceil() as u32, size.height().ceil() as u32);
    if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
        return Err("invalid Mermaid dimensions".to_string());
    }
    let mut pixmap = resvg::tiny_skia::Pixmap::new(width, height)
        .ok_or_else(|| "cannot allocate Mermaid image".to_string())?;
    pixmap.fill(resvg::tiny_skia::Color::from_rgba8(18, 28, 39, 255));
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::identity(),
        &mut pixmap.as_mut(),
    );
    let png = pixmap.encode_png().map_err(|error| error.to_string())?;
    load_from_memory(&png).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[kramli_test_macros::test]
    fn rasterize_svg_rejects_invalid_content() {
        assert!(rasterize_svg(b"not an SVG").is_err());
        assert!(rasterize_svg(&vec![b'x'; MAX_SVG_BYTES + 1]).is_err());
        assert!(rasterize_svg(
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="0" height="0"></svg>"#
        )
        .is_err());
        assert!(rasterize_svg(
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="5000" height="5000"></svg>"#
        )
        .is_err());
        for source in [
            "flowchart LR\nA-->B",
            "graph TD\nA-->B",
            "sequenceDiagram\nA->B",
            "classDiagram\nA",
            "stateDiagram\nA",
            "erDiagram\nA",
            "gantt\nA",
            "pie\nA",
            "mindmap\nA",
            "timeline\nA",
        ] {
            assert!(looks_like_mermaid(source));
        }
        assert!(!looks_like_mermaid("ordinary text"));
    }

    #[kramli_test_macros::test]
    fn renderer_ignores_empty_and_oversized_requests_and_resets_owner() {
        let mut renderer = MermaidRenderer::default();
        assert!(renderer
            .image("", &Picker::halfblocks(), Rect::new(0, 0, 0, 0))
            .is_none());
        assert!(renderer
            .image(
                &"x".repeat(MAX_SOURCE_BYTES + 1),
                &Picker::halfblocks(),
                Rect::new(0, 0, 1, 1)
            )
            .is_none());
        renderer.set_owner(Some(1));
        renderer.set_owner(Some(1));
        renderer.set_owner(Some(2));
        renderer.refresh();
        assert!(!renderer.needs_redraw());
        let protocol = Picker::halfblocks().new_resize_protocol(DynamicImage::new_rgba8(2, 2));
        assert!(render_request(
            "unused",
            Rect::new(0, 0, 4, 2),
            &Picker::halfblocks(),
            Some(protocol)
        )
        .is_ok());
        let picker = Picker::from_query_stdio().unwrap_or_else(|_| Picker::halfblocks());
        let protocol = picker.new_resize_protocol(DynamicImage::new_rgba8(2, 2));
        assert!(render_request("unused", Rect::new(0, 0, 4, 2), &picker, Some(protocol)).is_ok());
    }

    #[kramli_test_macros::test]
    fn executable_rejects_missing_and_invalid_sources() {
        let missing = PathBuf::from("/definitely/missing/mmdc");
        assert!(render_with_executable(&missing, "").is_err());
        assert!(render_with_executable(&missing, &"x".repeat(MAX_SOURCE_BYTES + 1)).is_err());
        assert!(render_with_executable(&missing, "flowchart LR\nA-->B").is_err());
        let script = std::env::temp_dir().join(format!(
            "kramli-mermaid-not-executable-{}",
            std::process::id()
        ));
        std::fs::write(&script, "#!/bin/sh\n").expect("mock file");
        assert!(render_with_executable(&script, "flowchart LR\nA-->B").is_err());
        let _ = std::fs::remove_file(script);
    }

    #[kramli_test_macros::test]
    #[cfg(unix)]
    fn executable_reports_stderr_and_missing_svg() {
        for (index, output) in ["failure\n", "ordinary text\n"].into_iter().enumerate() {
            let script = std::env::temp_dir().join(format!(
                "kramli-mermaid-failure-{}-{index}",
                std::process::id()
            ));
            std::fs::write(
                &script,
                format!(
                    "#!/bin/sh\ncat >/dev/null\nprintf '{output}' >&2\nprintf '{output}'\nexit 1\n"
                ),
            )
            .expect("mock renderer");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
            }
            assert!(render_with_executable(&script, "flowchart LR\nA-->B").is_err());
            let _ = std::fs::remove_file(script);
        }
        let root =
            std::env::temp_dir().join(format!("kramli-mermaid-config-{}", std::process::id()));
        let root_text = root.to_string_lossy().into_owned();
        std::fs::create_dir_all(&root).expect("Mermaid test config directory");
        crate::test_env::with_env_vars(
            &[
                (CONFIG_ENV, root_text.as_str()),
                (PUPPETEER_ENV, root_text.as_str()),
            ],
            || {
                assert_eq!(mermaid_config_arguments().unwrap().len(), 2);
                assert_eq!(puppeteer_arguments().unwrap().len(), 2);
            },
        );
        crate::test_env::with_env_vars(&[(CONFIG_ENV, ""), (PUPPETEER_ENV, "")], || {
            assert_eq!(mermaid_config_arguments().unwrap().len(), 2);
            assert_eq!(puppeteer_arguments().unwrap().len(), 2);
        });
    }

    #[kramli_test_macros::test]
    fn local_configuration_and_browser_discovery_use_only_existing_paths() {
        let root = std::env::temp_dir();
        let config = root.join("kramli-test-config.json");
        let puppeteer = root.join("kramli-test-puppeteer.json");
        crate::test_env::with_env_vars(
            &[
                (CONFIG_ENV, config.to_str().unwrap()),
                (PUPPETEER_ENV, puppeteer.to_str().unwrap()),
            ],
            || {
                assert_eq!(
                    mermaid_config_arguments().unwrap(),
                    vec!["--configFile", config.to_string_lossy().as_ref()]
                );
                assert_eq!(
                    puppeteer_arguments().unwrap(),
                    vec![
                        "--puppeteerConfigFile",
                        puppeteer.to_string_lossy().as_ref()
                    ]
                );
            },
        );
        crate::test_env::with_env_vars(&[(CHROME_ENV, "/definitely/missing/chrome")], || {
            assert!(chrome_executable().is_none());
            assert!(puppeteer_arguments().is_err());
        });
        crate::test_env::with_env_vars(&[("PATH", "/definitely/missing")], || {
            assert!(executable_in_path("missing-browser").is_none());
        });
        assert!(!mermaid_executable().as_os_str().is_empty());
    }

    fn completed_protocol() -> StatefulProtocol {
        Picker::halfblocks().new_resize_protocol(DynamicImage::new_rgba8(2, 2))
    }

    fn queue_result(
        renderer: &mut MermaidRenderer,
        source: &str,
        area: Rect,
        result: Result<StatefulProtocol, String>,
    ) {
        let (sender, receiver) = mpsc::channel();
        renderer.results = receiver;
        renderer
            .dirty
            .store(true, std::sync::atomic::Ordering::Release);
        renderer.pending.insert(source.to_string(), area);
        sender
            .send(MermaidResult {
                source: source.to_string(),
                area,
                result,
            })
            .expect("queue completed Mermaid render");
    }

    #[kramli_test_macros::test]
    fn renderer_reconciles_success_failure_and_stale_worker_results() {
        let area = Rect::new(0, 0, 12, 4);
        let mut renderer = MermaidRenderer::default();
        queue_result(&mut renderer, "stale", area, Ok(completed_protocol()));
        renderer.pending.clear();
        renderer.refresh();
        assert!(renderer.images.is_empty());

        queue_result(&mut renderer, "ready", area, Ok(completed_protocol()));
        renderer.refresh();
        assert_eq!(renderer.encoded_areas.get("ready"), Some(&area));
        assert!(renderer.needs_redraw());

        queue_result(&mut renderer, "ready", area, Err("renderer failed".into()));
        renderer.refresh();
        assert!(renderer.failed("ready"));
        assert!(!renderer.images.contains_key("ready"));
        assert!(!renderer.encoded_areas.contains_key("ready"));
    }

    #[kramli_test_macros::test]
    fn renderer_eviction_drops_cached_images_but_preserves_pending_work() {
        let area = Rect::new(0, 0, 12, 4);
        let mut renderer = MermaidRenderer::default();
        for index in 0..MAX_CACHED_IMAGES {
            let source = format!("diagram-{index}");
            queue_result(&mut renderer, &source, area, Ok(completed_protocol()));
            renderer.refresh();
        }
        assert_eq!(renderer.images.len(), MAX_CACHED_IMAGES);
        queue_result(&mut renderer, "new", area, Ok(completed_protocol()));
        renderer.pending.insert("diagram-0".into(), area);
        renderer.refresh();
        assert!(renderer.pending.contains_key("diagram-0"));
        assert!(!renderer.images.contains_key("diagram-1"));
        assert!(renderer.images.contains_key("diagram-0"));
        assert_eq!(renderer.images.len(), MAX_CACHED_IMAGES);
        assert!(renderer.recent.len() <= MAX_CACHED_IMAGES + 1);
    }

    #[kramli_test_macros::test]
    #[cfg(unix)]
    fn renderer_throttles_new_work_when_every_recent_source_is_pending() {
        let picker = Picker::halfblocks();
        let area = Rect::new(0, 0, 12, 4);
        let mut renderer = MermaidRenderer::default();
        for index in 0..MAX_CACHED_IMAGES {
            let source = format!("diagram-{index}");
            renderer.pending.insert(source.clone(), area);
            renderer.remember(&source);
        }
        assert_eq!(renderer.recent.len(), MAX_CACHED_IMAGES);
        let (request_sender, request_receiver) = mpsc::channel();
        renderer.requests = request_sender;
        renderer.remember("diagram-0");
        assert!(renderer.recent.len() >= MAX_CACHED_IMAGES);
        assert!(renderer
            .recent
            .iter()
            .all(|source| renderer.pending.contains_key(source)));
        assert!(renderer.image("another", &picker, area).is_none());
        assert!(!renderer.pending.contains_key("another"));
        drop(request_receiver);
        let mut available_worker = MermaidRenderer {
            requests: renderer.requests.clone(),
            ..MermaidRenderer::default()
        };
        assert!(available_worker
            .image("unavailable", &picker, area)
            .is_none());
        assert!(available_worker.failed("unavailable"));
    }

    #[kramli_test_macros::test]
    #[cfg(unix)]
    fn executable_rejects_empty_success_and_oversized_output() {
        use std::os::unix::fs::PermissionsExt;

        let root = std::env::temp_dir().join(format!(
            "kramli-mermaid-output-contract-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).expect("test directory");
        let empty = root.join("empty.sh");
        std::fs::write(&empty, "#!/bin/sh\ncat >/dev/null\nexit 0\n").unwrap();
        let oversized = root.join("oversized.sh");
        std::fs::write(
            &oversized,
            "#!/bin/sh\ncat >/dev/null\npython3 -c 'import sys; sys.stdout.write(\"x\" * 8388609)'\n",
        )
        .unwrap();
        for script in [&empty, &oversized] {
            std::fs::set_permissions(script, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        crate::test_env::with_env_vars(
            &[
                (CONFIG_ENV, root.to_str().unwrap()),
                (PUPPETEER_ENV, root.to_str().unwrap()),
            ],
            || {
                let error = render_with_executable(&empty, "flowchart LR\nA-->B").unwrap_err();
                assert!(error.contains("no SVG"), "{error}");
                let error = render_with_executable(&oversized, "flowchart LR\nA-->B").unwrap_err();
                assert!(error.contains("too large"), "{error}");
                let missing = PathBuf::from("kramli-no-such-mermaid-executable");
                assert!(render_with_executable(&missing, "flowchart LR\nA-->B").is_err());
            },
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[kramli_test_macros::test]
    fn renderer_returns_cached_image_and_reencodes_when_area_changes() {
        let picker = Picker::halfblocks();
        let area = Rect::new(0, 0, 4, 1);
        let mut renderer = MermaidRenderer::default();
        queue_result(&mut renderer, "diagram", area, Ok(completed_protocol()));
        renderer.refresh();
        assert!(renderer.image("diagram", &picker, area).is_some());
        assert!(renderer.image("diagram", &picker, area).is_some());
        assert!(renderer
            .image("diagram", &picker, Rect::new(0, 0, 5, 2))
            .is_none());
        assert!(renderer.pending.contains_key("diagram"));
        assert!(renderer.image("diagram", &picker, area).is_none());
    }

    #[kramli_test_macros::test]
    fn renderer_drops_request_when_worker_channel_is_closed() {
        let mut renderer = MermaidRenderer::default();
        let (_sender, receiver) = mpsc::channel::<MermaidRequest>();
        renderer.requests = _sender;
        drop(receiver);
        assert!(renderer
            .image("diagram", &Picker::halfblocks(), Rect::new(0, 0, 4, 1))
            .is_none());
        assert!(renderer.failed("diagram"));
    }

    #[kramli_test_macros::test]
    fn renderer_does_not_schedule_new_work_at_cache_capacity_with_pending_request() {
        let picker = Picker::halfblocks();
        let area = Rect::new(0, 0, 4, 1);
        let mut renderer = MermaidRenderer::default();
        for index in 0..MAX_CACHED_IMAGES {
            let source = format!("cached-{index}");
            renderer.recent.push_back(source.clone());
            if index == 0 {
                renderer.pending.insert(source, area);
            }
        }
        renderer.pending.insert("cached-0".into(), area);
        assert!(renderer.image("new", &picker, area).is_none());
        assert!(!renderer.pending.contains_key("new"));
    }

    #[kramli_test_macros::test]
    fn renderer_reuses_cached_image_when_area_is_unchanged() {
        let picker = Picker::halfblocks();
        let area = Rect::new(0, 0, 4, 1);
        let mut renderer = MermaidRenderer::default();
        queue_result(&mut renderer, "cached", area, Ok(completed_protocol()));
        renderer.refresh();
        assert!(renderer.image("cached", &picker, area).is_some());
        assert!(renderer.pending.is_empty());
    }

    #[kramli_test_macros::test]
    fn mermaid_cli_reports_local_configuration_and_browser_paths() {
        let root =
            std::env::temp_dir().join(format!("kramli-mermaid-discovery-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("discovery fixture");
        let chrome = root.join("chrome");
        std::fs::write(&chrome, b"local browser placeholder").expect("browser fixture");

        crate::test_env::with_env_vars(&[(CHROME_ENV, chrome.to_str().unwrap())], || {
            assert_eq!(chrome_executable(), Some(chrome.clone()));
            let args = puppeteer_arguments().expect("puppeteer config");
            assert!(args[1].contains("puppeteer.json"));
            assert!(mermaid_config_arguments().unwrap()[1].contains("config.json"));
        });
        crate::test_env::with_env_vars(
            &[(CHROME_ENV, ""), ("PATH", root.to_str().unwrap())],
            || {
                assert_eq!(executable_in_path("chrome"), Some(chrome.clone()));
            },
        );
        crate::test_env::with_env_vars(&[("PATH", "")], || {
            assert!(executable_in_path("missing-browser").is_none());
        });
        if cfg!(target_os = "macos") {
            crate::test_env::with_env_vars(&[(CHROME_ENV, "")], || {
                if let Some(executable) = chrome_executable() {
                    assert!(executable.is_file());
                }
            });
        }
        if cfg!(target_os = "windows") {
            let suffix = "Google/Chrome/Application/chrome.exe";
            let program_files = root.join("program-files");
            let discovered = program_files.join(suffix);
            std::fs::create_dir_all(discovered.parent().unwrap()).unwrap();
            std::fs::write(&discovered, b"local browser placeholder").unwrap();
            crate::test_env::with_env_vars(
                &[
                    (CHROME_ENV, ""),
                    ("PROGRAMFILES", program_files.to_str().unwrap()),
                    ("PROGRAMFILES(X86)", ""),
                    ("LOCALAPPDATA", ""),
                ],
                || {
                    assert_eq!(chrome_executable(), Some(discovered.clone()));
                },
            );
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[kramli_test_macros::test]
    fn renderer_caches_failures_instead_of_respawning() {
        let mut renderer = MermaidRenderer::default();
        let source = "not a mermaid diagram";
        crate::test_env::with_env_vars(&[], || {
            assert!(renderer
                .image(source, &Picker::halfblocks(), Rect::new(0, 0, 60, 12))
                .is_none());
            renderer.wait_for_completion();
        });
        assert!(renderer.failed(source));
        assert!(renderer
            .image(source, &Picker::halfblocks(), Rect::new(0, 0, 60, 12))
            .is_none());
    }

    #[kramli_test_macros::test]
    #[cfg(unix)]
    fn executable_timeout_kills_the_render_process_and_reports_an_error() {
        use std::os::unix::fs::PermissionsExt;

        let script =
            std::env::temp_dir().join(format!("kramli-mermaid-timeout-{}", std::process::id()));
        std::fs::write(&script, "#!/bin/sh\ncat >/dev/null\nsleep 30\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        let error = render_with_executable(&script, "flowchart LR\nA-->B").unwrap_err();
        assert_eq!(error, "Mermaid rendering timed out");
        let _ = std::fs::remove_file(script);
    }

    #[kramli_test_macros::test]
    #[cfg(unix)]
    fn executable_rejects_invalid_configuration_and_closes_its_input() {
        use std::os::unix::fs::PermissionsExt;

        let root = std::env::temp_dir().join(format!(
            "kramli-mermaid-config-errors-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).expect("config error test directory");
        let blocked = root.join("blocked");
        std::fs::write(&blocked, "not a directory").unwrap();
        let chrome = root.join("chrome");
        std::fs::write(&chrome, b"local browser placeholder").unwrap();
        crate::test_env::with_env_vars(
            &[
                (CHROME_ENV, chrome.to_str().unwrap()),
                ("TMPDIR", blocked.to_str().unwrap()),
            ],
            || {
                assert!(mermaid_config_arguments().is_err());
                assert!(puppeteer_arguments().is_err());
            },
        );

        let script = root.join("renderer.sh");
        std::fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        crate::test_env::with_env_vars(
            &[
                (CONFIG_ENV, script.to_str().unwrap()),
                (PUPPETEER_ENV, script.to_str().unwrap()),
            ],
            || {
                let error = render_with_executable(&script, "flowchart LR\nA-->B").unwrap_err();
                assert!(error.contains("no SVG"), "{error}");
            },
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[kramli_test_macros::test]
    fn merman_renders_supported_diagrams_without_external_tools() {
        for source in [
            "flowchart LR\nA[Start] --> B{Works?}\nB -->|Yes| C[Done]\nB -->|No| D[Retry]",
            "sequenceDiagram\nAlice->>Bob: Request\nBob-->>Alice: Response",
            "gantt\ntitle Roadmap\nsection Core\nTask one :a1, 2026-12-29, 3d\nTask two :a2, after a1, 2d",
            "mindmap\n  root((Mermaid))\n    Flowchart\n    Sequence\n    Gantt",
        ] {
            let svg = render_with_merman(source).unwrap_or_else(|error| panic!("{source}: {error}"));
            assert!(svg.starts_with(b"<svg"), "{source}");
            let image = rasterize_svg(&svg).unwrap_or_else(|error| panic!("{source}: {error}"));
            assert!(image.width() > 0 && image.height() > 0);
        }
    }

    #[kramli_test_macros::test]
    #[cfg(unix)]
    fn executable_returns_only_the_svg_payload() {
        let root =
            std::env::temp_dir().join(format!("kramli-mermaid-success-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("successful renderer fixture");
        let script = root.join("renderer.sh");
        std::fs::write(&script, "#!/bin/sh\ncat >/dev/null\nprintf 'renderer log\\n<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"2\" height=\"2\"></svg>'\n")
            .expect("mock renderer");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        crate::test_env::with_env_vars(
            &[
                (COMMAND_ENV, script.to_str().unwrap()),
                (CONFIG_ENV, root.to_str().unwrap()),
                (PUPPETEER_ENV, root.to_str().unwrap()),
            ],
            || {
                let svg = render_with_merman("flowchart LR\nA-->B").expect("SVG output");
                assert!(svg.starts_with(b"<svg"));
                let image = rasterize_svg(&svg).expect("SVG rasterization");
                assert!(image.width() > 2 && image.height() > 2);
                assert!(render_request(
                    "flowchart LR\nA-->B",
                    Rect::new(0, 0, 4, 2),
                    &Picker::halfblocks(),
                    None
                )
                .is_ok());
            },
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
