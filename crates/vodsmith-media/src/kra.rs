//! Krita `.kra` files.
//!
//! A `.kra` is a ZIP: `mimetype`, `maindoc.xml` (the layer stack, top layer
//! first), `mergedimage.png` (the flattened picture Krita writes on every
//! save), and `<image name>/layers/` with the pixels of paint layers (tiled
//! LZF) and, for vector layers, `<filename>.shapelayer/content.svg`.
//!
//! What is done where (decided after trying `kritarunner` 6.0.4 headless, see
//! `assets/krita/vodsmith_thumb.py`):
//! - **Rust, in the ZIP**: reading the layer stack, finding the layer to
//!   insert above and the vector layer whose only text is a number, and
//!   changing that number. Krita's Python API cannot edit the text of a text
//!   shape.
//! - **Krita (headless)**: adding the frame as a paint layer and saving, so
//!   the tiled pixel format is written by Krita itself ([`add_layer`]).
//! - **Rust**: the JPG, cut from the `mergedimage.png` Krita saved, lowering
//!   the quality until it fits in 2 MB ([`export_jpg`]).

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::error::{MediaError, Result};

/// The script `kritarunner` runs; embedded so the binary does not depend on
/// the repository.
pub const KRITA_SCRIPT: &str = include_str!("../assets/krita/vodsmith_thumb.py");
const SCRIPT_MODULE: &str = "vodsmith_thumb";
/// The most Krita may take to open, add a layer and save.
const KRITA_TIMEOUT: Duration = Duration::from_secs(300);
/// The JPG must fit YouTube's 2 MB thumbnail limit.
pub const MAX_JPG_BYTES: usize = 2_000_000;
/// The first JPG quality tried.
pub const START_QUALITY: u8 = 92;
const MIN_QUALITY: u8 = 40;
const QUALITY_STEP: u8 = 4;

fn invalid(msg: impl Into<String>) -> MediaError {
    MediaError::Invalid(msg.into())
}

// ------------------------------------------------------------ maindoc.xml

/// One top-level layer of the document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KraLayer {
    pub name: String,
    /// `paintlayer`, `shapelayer` (vector), `grouplayer`, ...
    pub nodetype: String,
    /// The name of its data inside the ZIP (`layer5`, `layer2`).
    pub filename: Option<String>,
    pub visible: bool,
}

/// What `maindoc.xml` says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KraDoc {
    /// The image name; also the folder in the ZIP.
    pub image: String,
    pub width: u32,
    pub height: u32,
    /// `RGBA` is 8 bits per channel; `RGBA16` is 16.
    pub colorspace: String,
    /// Top-level layers, top first (the file's order).
    pub layers: Vec<KraLayer>,
}

fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest.find(';') else { break };
        let ent = &rest[1..end];
        match ent {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ => match ent
                .strip_prefix("#x")
                .map(|h| u32::from_str_radix(h, 16))
                .or_else(|| ent.strip_prefix('#').map(str::parse::<u32>))
                .and_then(std::result::Result::ok)
                .and_then(char::from_u32)
            {
                Some(c) => out.push(c),
                None => out.push_str(&rest[..=end]),
            },
        }
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out
}

/// A start or self-closing tag: its name and attributes.
struct Tag {
    name: String,
    attrs: Vec<(String, String)>,
}

impl Tag {
    fn attr(&self, key: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

enum Event {
    Start(Tag),
    End,
}

/// A small XML tokenizer: tags and attributes only (text, comments, the
/// prolog and the doctype are skipped). Enough for `maindoc.xml`, which Krita
/// writes without CDATA.
fn events(xml: &str) -> Vec<Event> {
    let b = xml.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'<' {
            i += 1;
            continue;
        }
        if xml[i..].starts_with("<!--") {
            i = xml[i..].find("-->").map_or(b.len(), |e| i + e + 3);
            continue;
        }
        if xml[i..].starts_with("<?") || xml[i..].starts_with("<!") {
            i = xml[i..].find('>').map_or(b.len(), |e| i + e + 1);
            continue;
        }
        // Find the closing '>' outside quotes.
        let mut j = i + 1;
        let mut quote = 0u8;
        while j < b.len() {
            match (quote, b[j]) {
                (0, b'"' | b'\'') => quote = b[j],
                (q, c) if q != 0 && c == q => quote = 0,
                (0, b'>') => break,
                _ => {}
            }
            j += 1;
        }
        let inner = &xml[i + 1..j.min(b.len())];
        i = j + 1;
        if inner.starts_with('/') {
            out.push(Event::End);
            continue;
        }
        let self_closing = inner.ends_with('/');
        let inner = inner.trim_end_matches('/');
        let name_end = inner
            .find(|c: char| c.is_whitespace())
            .unwrap_or(inner.len());
        let name = inner[..name_end].to_string();
        let mut attrs = Vec::new();
        let mut rest = inner[name_end..].trim_start();
        while let Some(eq) = rest.find('=') {
            let key = rest[..eq].trim().to_string();
            let after = rest[eq + 1..].trim_start();
            let Some(q) = after.chars().next().filter(|c| *c == '"' || *c == '\'') else {
                break;
            };
            let Some(end) = after[1..].find(q) else { break };
            attrs.push((key, unescape(&after[1..1 + end])));
            rest = after[end + 2..].trim_start();
        }
        out.push(Event::Start(Tag { name, attrs }));
        if self_closing {
            out.push(Event::End);
        }
    }
    out
}

/// Parses `maindoc.xml`.
pub fn parse_maindoc(xml: &str) -> Result<KraDoc> {
    let mut stack: Vec<String> = Vec::new();
    let mut image: Option<(String, u32, u32, String)> = None;
    let mut layers = Vec::new();
    for ev in events(xml) {
        match ev {
            Event::Start(tag) => {
                if tag.name == "IMAGE" && stack.len() == 1 && image.is_none() {
                    let num = |k: &str| tag.attr(k).and_then(|v| v.trim().parse::<u32>().ok());
                    image = Some((
                        tag.attr("name").unwrap_or_default().to_string(),
                        num("width").ok_or_else(|| invalid("maindoc.xml: IMAGE has no width"))?,
                        num("height").ok_or_else(|| invalid("maindoc.xml: IMAGE has no height"))?,
                        tag.attr("colorspacename").unwrap_or("RGBA").to_string(),
                    ));
                }
                // Top-level: DOC > IMAGE > layers > layer.
                if tag.name == "layer" && stack == ["DOC", "IMAGE", "layers"] {
                    layers.push(KraLayer {
                        name: tag.attr("name").unwrap_or_default().to_string(),
                        nodetype: tag.attr("nodetype").unwrap_or_default().to_string(),
                        filename: tag.attr("filename").map(String::from),
                        visible: tag.attr("visible") != Some("0"),
                    });
                }
                stack.push(tag.name);
            }
            Event::End => {
                stack.pop();
            }
        }
    }
    let (image, width, height, colorspace) =
        image.ok_or_else(|| invalid("maindoc.xml has no IMAGE element"))?;
    Ok(KraDoc {
        image,
        width,
        height,
        colorspace,
        layers,
    })
}

/// Whether a layer name is a background screenshot: an EverQuest screenshot
/// (`EQ000052.jpg`) or a frame or image added by VODsmith (every layer
/// VODsmith adds is named `*.jpg`, see [`layer_name_for`]).
pub fn is_background_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.ends_with(".jpg") || lower.ends_with(".jpeg")
}

/// Where a new background goes: the index (from the top) of the highest
/// background layer, so the new layer lands directly above it and under the
/// logos. Falls back to the layer named `Base`, then to the bottom layer.
pub fn insertion_point(doc: &KraDoc) -> Option<usize> {
    doc.layers
        .iter()
        .position(|l| l.nodetype == "paintlayer" && is_background_name(&l.name))
        .or_else(|| doc.layers.iter().position(|l| l.name == "Base"))
        .or_else(|| doc.layers.len().checked_sub(1))
}

/// The name of the layer made from `image`: the file name when it is a JPG,
/// else `<stem>.jpg`, so the next episode finds it as a background.
pub fn layer_name_for(image: &Path) -> String {
    let name = image
        .file_name()
        .map_or_else(|| "frame.jpg".into(), |n| n.to_string_lossy().into_owned());
    if is_background_name(&name) {
        return name;
    }
    let stem = image
        .file_stem()
        .map_or_else(|| "frame".into(), |n| n.to_string_lossy().into_owned());
    format!("{stem}.jpg")
}

// ------------------------------------------------------------- the number

/// The number text of an SVG: `Some` when the SVG has exactly one `<text>`
/// element and its text (tags removed, trimmed) is only digits.
pub fn svg_number(svg: &str) -> Option<u32> {
    let (start, end) = single_text_span(svg)?;
    let digits = strip_tags(&svg[start..end]);
    let t = digits.trim();
    (!t.is_empty() && t.len() <= 9 && t.bytes().all(|b| b.is_ascii_digit()))
        .then(|| t.parse().ok())
        .flatten()
}

/// Byte range of the content of the one `<text ...>...</text>` element.
fn single_text_span(svg: &str) -> Option<(usize, usize)> {
    let mut found = None;
    let mut from = 0;
    while let Some(i) = svg[from..].find("<text") {
        let at = from + i;
        let after = svg[at + 5..].chars().next()?;
        if !(after.is_whitespace() || after == '>') {
            from = at + 5;
            continue;
        }
        if found.is_some() {
            return None;
        }
        let open_end = at + svg[at..].find('>')?;
        if svg[..open_end].ends_with('/') {
            return None;
        }
        let close = open_end + svg[open_end..].find("</text>")?;
        found = Some((open_end + 1, close));
        from = close;
    }
    found
}

fn strip_tags(s: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    out
}

/// `svg` with the number of its one text element replaced by `new`; returns
/// the new SVG and the old number. `None` when [`svg_number`] is `None`.
pub fn set_svg_number(svg: &str, new: u32) -> Option<(String, u32)> {
    let old = svg_number(svg)?;
    let (start, end) = single_text_span(svg)?;
    let inner = &svg[start..end];
    // Replace the digits outside of tags (the text may sit in a <tspan>).
    let mut out = String::with_capacity(svg.len());
    out.push_str(&svg[..start]);
    let mut in_tag = false;
    let mut replaced = false;
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '<' => {
                in_tag = true;
                out.push(c);
            }
            '>' => {
                in_tag = false;
                out.push(c);
            }
            d if !in_tag && d.is_ascii_digit() => {
                if !replaced {
                    out.push_str(&new.to_string());
                    replaced = true;
                }
                while chars.peek().is_some_and(char::is_ascii_digit) {
                    chars.next();
                }
            }
            c => out.push(c),
        }
    }
    out.push_str(&svg[end..]);
    Some((out, old))
}

/// The vector layer that holds the episode number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NumberLayer {
    pub layer_name: String,
    /// The SVG's path inside the ZIP.
    pub entry: String,
    pub number: u32,
}

fn svg_entry(doc: &KraDoc, layer: &KraLayer) -> Option<String> {
    Some(format!(
        "{}/layers/{}.shapelayer/content.svg",
        doc.image,
        layer.filename.as_deref()?
    ))
}

fn read_entry<R: Read + std::io::Seek>(
    zip: &mut ZipArchive<R>,
    name: &str,
) -> Result<Option<Vec<u8>>> {
    match zip.by_name(name) {
        Ok(mut f) => {
            let mut buf = Vec::with_capacity(f.size() as usize);
            f.read_to_end(&mut buf)
                .map_err(|e| invalid(format!("cannot read {name} from the .kra: {e}")))?;
            Ok(Some(buf))
        }
        Err(zip::result::ZipError::FileNotFound) => Ok(None),
        Err(e) => Err(invalid(format!("cannot read {name} from the .kra: {e}"))),
    }
}

/// The topmost visible vector layer whose only text is a number.
pub fn find_number_layer<R: Read + std::io::Seek>(
    zip: &mut ZipArchive<R>,
    doc: &KraDoc,
) -> Result<Option<NumberLayer>> {
    for layer in doc
        .layers
        .iter()
        .filter(|l| l.nodetype == "shapelayer" && l.visible)
    {
        let Some(entry) = svg_entry(doc, layer) else {
            continue;
        };
        let Some(bytes) = read_entry(zip, &entry)? else {
            continue;
        };
        if let Some(number) = svg_number(&String::from_utf8_lossy(&bytes)) {
            return Ok(Some(NumberLayer {
                layer_name: layer.name.clone(),
                entry,
                number,
            }));
        }
    }
    Ok(None)
}

// ----------------------------------------------------------------- the ZIP

fn open_zip(path: &Path) -> Result<ZipArchive<std::fs::File>> {
    let f = std::fs::File::open(path).map_err(|e| MediaError::io(path, e))?;
    ZipArchive::new(f).map_err(|e| invalid(format!("{} is not a .kra file: {e}", path.display())))
}

/// Reads `maindoc.xml` of a `.kra`.
pub fn read_doc(path: &Path) -> Result<KraDoc> {
    let mut zip = open_zip(path)?;
    doc_of(&mut zip, path)
}

fn doc_of(zip: &mut ZipArchive<std::fs::File>, path: &Path) -> Result<KraDoc> {
    let xml = read_entry(zip, "maindoc.xml")?
        .ok_or_else(|| invalid(format!("{} has no maindoc.xml", path.display())))?;
    parse_maindoc(&String::from_utf8_lossy(&xml))
}

/// What is known about a template before it is used.
#[derive(Clone, Debug)]
pub struct Inspected {
    pub doc: KraDoc,
    pub number: Option<NumberLayer>,
}

/// Reads the layer stack and the number layer of a `.kra`.
pub fn inspect(path: &Path) -> Result<Inspected> {
    let mut zip = open_zip(path)?;
    let doc = doc_of(&mut zip, path)?;
    let number = find_number_layer(&mut zip, &doc)?;
    Ok(Inspected { doc, number })
}

/// Copies `src` to `dst` as a ZIP, replacing the text of `number` (when
/// given) by `new`. All other entries are copied as they are, in order, so
/// `mimetype` stays first and stored.
pub fn copy_with_number(src: &Path, dst: &Path, number: Option<(&NumberLayer, u32)>) -> Result<()> {
    let mut zip = open_zip(src)?;
    let out = std::fs::File::create(dst).map_err(|e| MediaError::io(dst, e))?;
    let mut w = ZipWriter::new(std::io::BufWriter::new(out));
    let zerr = |e: zip::result::ZipError| invalid(format!("cannot write {}: {e}", dst.display()));
    for i in 0..zip.len() {
        let name = zip
            .name_for_index(i)
            .and_then(|n| n.ok())
            .map(|n| n.into_owned())
            .ok_or_else(|| invalid("bad entry in the .kra"))?;
        match number.filter(|(n, _)| n.entry == name) {
            Some((_, new)) => {
                let mut svg = String::new();
                zip.by_index(i)
                    .map_err(zerr)?
                    .read_to_string(&mut svg)
                    .map_err(|e| invalid(format!("cannot read {name}: {e}")))?;
                let (edited, _) = set_svg_number(&svg, new)
                    .ok_or_else(|| invalid(format!("{name} no longer holds a number")))?;
                let opts =
                    SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
                w.start_file(name, opts).map_err(zerr)?;
                w.write_all(edited.as_bytes())
                    .map_err(|e| MediaError::io(dst, e))?;
            }
            None => w
                .raw_copy_file(zip.by_index_raw(i).map_err(zerr)?)
                .map_err(zerr)?,
        }
    }
    let mut inner = w.finish().map_err(zerr)?;
    inner.flush().map_err(|e| MediaError::io(dst, e))?;
    inner
        .into_inner()
        .map_err(|e| MediaError::io(dst, e.into_error()))?
        .sync_all()
        .map_err(|e| MediaError::io(dst, e))?;
    Ok(())
}

// ----------------------------------------------------------------- Krita

/// `kritarunner`: `$VODSMITH_KRITARUNNER`, else the one on `PATH`.
pub fn kritarunner() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("VODSMITH_KRITARUNNER").filter(|p| !p.is_empty()) {
        let p = PathBuf::from(p);
        return p.is_file().then_some(p);
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|d| d.join("kritarunner"))
        .find(|p| p.is_file())
}

/// Krita's own XDG folders under the job's scratch folder.
struct KritaDirs {
    config: PathBuf,
    data: PathBuf,
    cache: PathBuf,
    runtime: PathBuf,
}

impl KritaDirs {
    fn create(work: &Path) -> Result<Self> {
        let root = work.join("krita-home");
        let dirs = Self {
            config: root.join("config"),
            data: root.join("data"),
            cache: root.join("cache"),
            runtime: root.join("run"),
        };
        for d in [&dirs.config, &dirs.data, &dirs.cache, &dirs.runtime] {
            std::fs::create_dir_all(d).map_err(|e| MediaError::io(d, e))?;
        }
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::Permissions::from_mode(0o700);
            std::fs::set_permissions(&dirs.runtime, mode)
                .map_err(|e| MediaError::io(&dirs.runtime, e))?;
        }
        Ok(dirs)
    }
}

/// The `kritarunner` command line and environment (no stdio yet).
fn krita_command(
    runner: &Path,
    module: &str,
    py_path: &std::ffi::OsStr,
    job: &Path,
    xdg: &KritaDirs,
) -> Command {
    let mut cmd = Command::new(runner);
    cmd.args(["-s", module])
        // No display: Krita must not open a window or talk to X or Wayland.
        .env("QT_QPA_PLATFORM", "offscreen")
        .env("PYTHONPATH", py_path)
        .env("VODSMITH_KRA_JOB", job)
        .env("XDG_CONFIG_HOME", &xdg.config)
        .env("XDG_DATA_HOME", &xdg.data)
        .env("XDG_CACHE_HOME", &xdg.cache)
        .env("XDG_RUNTIME_DIR", &xdg.runtime)
        // No session bus: no kdialog or portal boxes, nothing reaches the
        // user's desktop.
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .stdin(Stdio::null());
    cmd
}

/// Owns a child process and kills and reaps it on drop, so it cannot outlive
/// the call on a panic, an early return or a cancel.
struct ChildGuard(Option<Child>);

impl ChildGuard {
    fn stop(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Exit {
    Done,
    Cancelled,
    TimedOut,
}

/// Spawns `cmd` and waits for it, killing it on timeout, on `cancel` or if
/// this function unwinds.
fn run_child(
    mut cmd: Command,
    what: &Path,
    cancel: Option<&AtomicBool>,
    timeout: Duration,
) -> Result<Exit> {
    let mut guard = ChildGuard(Some(cmd.spawn().map_err(|e| MediaError::io(what, e))?));
    let started = Instant::now();
    loop {
        let child = guard.0.as_mut().expect("child is held until stop");
        match child.try_wait() {
            Ok(Some(_)) => {
                guard.0 = None;
                return Ok(Exit::Done);
            }
            Ok(None) if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) => {
                guard.stop();
                return Ok(Exit::Cancelled);
            }
            Ok(None) if started.elapsed() > timeout => {
                guard.stop();
                return Ok(Exit::TimedOut);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(MediaError::io(what, e)),
        }
    }
}

#[derive(Serialize)]
struct Job<'a> {
    input: &'a Path,
    output: &'a Path,
    raw: &'a Path,
    layer_name: &'a str,
    above_index: usize,
    above_name: &'a str,
    result: &'a Path,
}

#[derive(Deserialize)]
struct JobResult {
    ok: bool,
    #[serde(default)]
    error: String,
}

/// Opens `input` in headless Krita, adds `raw` (width x height BGRA bytes) as
/// a paint layer called `layer_name` directly above the top-level layer
/// `above_index` (from the top; `above_name` is its name) and saves `output`.
/// `work` is a scratch folder for the job file, the script and Krita's logs.
pub fn add_layer(
    input: &Path,
    output: &Path,
    raw: &Path,
    layer_name: &str,
    above: (usize, &str),
    work: &Path,
) -> Result<()> {
    add_layer_cancellable(input, output, raw, layer_name, above, work, None)
}

/// [`add_layer`] that stops Krita (within about 100 ms) once `cancel` is set.
pub fn add_layer_cancellable(
    input: &Path,
    output: &Path,
    raw: &Path,
    layer_name: &str,
    above: (usize, &str),
    work: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<()> {
    let job = Job {
        input,
        output,
        raw,
        layer_name,
        above_index: above.0,
        above_name: above.1,
        result: Path::new(""),
    };
    run_script(
        SCRIPT_MODULE,
        KRITA_SCRIPT,
        serde_json::to_value(&job)?,
        work,
        cancel,
    )?;
    if !output.is_file() {
        return Err(invalid(format!("Krita did not write {}", output.display())));
    }
    Ok(())
}

/// Runs the embedded Python `source` (module `module`) in headless Krita
/// with `job` (a JSON object; `result` is added) and waits for its result
/// file. Hermetic: Krita's own XDG folders under `work`, no display, no
/// session bus; the child is killed on timeout, cancel or unwind.
pub(crate) fn run_script(
    module: &str,
    source: &str,
    job: serde_json::Value,
    work: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<()> {
    let runner = kritarunner().ok_or_else(|| {
        invalid(
            "kritarunner (part of Krita) was not found on PATH; install Krita or set \
             VODSMITH_KRITARUNNER to the kritarunner binary",
        )
    })?;
    std::fs::create_dir_all(work).map_err(|e| MediaError::io(work, e))?;
    let script_dir = work.join("script");
    std::fs::create_dir_all(&script_dir).map_err(|e| MediaError::io(&script_dir, e))?;
    let script = script_dir.join(format!("{module}.py"));
    std::fs::write(&script, source).map_err(|e| MediaError::io(&script, e))?;
    let result = work.join("result.json");
    let _ = std::fs::remove_file(&result);
    let job_path = work.join("job.json");
    let mut job = job;
    job["result"] = serde_json::Value::String(result.to_string_lossy().into_owned());
    std::fs::write(&job_path, serde_json::to_vec_pretty(&job)?)
        .map_err(|e| MediaError::io(&job_path, e))?;

    let log = work.join("krita.log");
    let log_file = std::fs::File::create(&log).map_err(|e| MediaError::io(&log, e))?;
    let log_err = log_file.try_clone().map_err(|e| MediaError::io(&log, e))?;
    let mut py_path = std::ffi::OsString::from(&script_dir);
    if let Some(old) = std::env::var_os("PYTHONPATH").filter(|p| !p.is_empty()) {
        py_path.push(":");
        py_path.push(old);
    }
    // Krita's own config, data and cache live in the scratch folder: a
    // headless run never reads or writes the user's `~/.config/kritarc` (Krita
    // may be open) and does not depend on the caller's XDG variables.
    let xdg = KritaDirs::create(work)?;
    let mut cmd = krita_command(&runner, module, &py_path, &job_path, &xdg);
    cmd.stdout(Stdio::from(log_file))
        .stderr(Stdio::from(log_err));
    // Rust opens every file close-on-exec, so nothing of ours but the log
    // reaches the child.
    match run_child(cmd, &runner, cancel, KRITA_TIMEOUT)? {
        Exit::Done => {}
        Exit::Cancelled => return Err(invalid("cancelled while Krita was running")),
        Exit::TimedOut => {
            return Err(invalid(format!(
                "Krita did not finish within {} s (log: {})",
                KRITA_TIMEOUT.as_secs(),
                log.display()
            )));
        }
    }
    let tail = || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .rev()
            .take(5)
            .collect::<Vec<_>>()
            .join(" | ")
    };
    let body = std::fs::read(&result).map_err(|_| {
        invalid(format!(
            "Krita ran but reported no result (its output: {})",
            tail()
        ))
    })?;
    let r: JobResult = serde_json::from_slice(&body)?;
    if !r.ok {
        return Err(invalid(format!("Krita failed: {}", r.error)));
    }
    Ok(())
}

// ------------------------------------------------------------------ the JPG

/// The flattened picture Krita saved in the `.kra`.
pub fn merged_image(kra: &Path) -> Result<Vec<u8>> {
    let mut zip = open_zip(kra)?;
    read_entry(&mut zip, "mergedimage.png")?.ok_or_else(|| {
        invalid(format!(
            "{} has no mergedimage.png; open and save it in Krita once",
            kra.display()
        ))
    })
}

/// Lowers the JPG quality from `start` in steps until `encode(quality)` is at
/// most `max_bytes`. Returns the bytes and the quality used.
pub fn search_quality(
    start: u8,
    max_bytes: usize,
    mut encode: impl FnMut(u8) -> Result<Vec<u8>>,
) -> Result<(Vec<u8>, u8)> {
    let mut q = start;
    loop {
        let jpg = encode(q)?;
        if jpg.len() <= max_bytes {
            return Ok((jpg, q));
        }
        if q <= MIN_QUALITY {
            return Err(invalid(format!(
                "the thumbnail is {} bytes even at JPG quality {q}; the limit is {max_bytes}",
                jpg.len()
            )));
        }
        q = q.saturating_sub(QUALITY_STEP).max(MIN_QUALITY);
    }
}

/// The exported JPG.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportedJpg {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub quality: u8,
    pub bytes: u64,
    /// The same picture as a PNG beside it, when that is at most
    /// [`MAX_JPG_BYTES`] (YouTube's limit): lossless, the one to upload.
    /// `None` when the PNG would be too large.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub png: Option<PathBuf>,
    /// The copy beside the episode's rendered video, in the export folder
    /// (see [`crate::thumb::make::copy_beside_video`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beside_video: Option<PathBuf>,
}

/// Writes `jpg` from the picture saved in `kra`: quality 92, lowered until
/// the file is at most [`MAX_JPG_BYTES`]. Atomic.
pub fn export_jpg(kra: &Path, jpg: &Path) -> Result<ExportedJpg> {
    let png = merged_image(kra)?;
    let bad = |e: image::ImageError| invalid(format!("{}: {e}", kra.display()));
    let img = image::load_from_memory_with_format(&png, image::ImageFormat::Png).map_err(bad)?;
    write_limited_jpg(&img.to_rgb8(), jpg)
}

/// Writes `rgb` as a JPG at `jpg`: quality 92, lowered until the file is at
/// most [`MAX_JPG_BYTES`]. Atomic. Shared by the Krita and the native
/// thumbnail routes. Also writes `<same name>.png` when the PNG is
/// at most that size (else removes an older one): YouTube takes either, and
/// a PNG that fits loses nothing.
pub fn write_limited_jpg(rgb: &image::RgbImage, jpg: &Path) -> Result<ExportedJpg> {
    let bad = |e: image::ImageError| invalid(format!("{}: {e}", jpg.display()));
    let (width, height) = rgb.dimensions();
    let (bytes, quality) = search_quality(START_QUALITY, MAX_JPG_BYTES, |q| {
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, q)
            .encode_image(rgb)
            .map_err(bad)?;
        Ok(out)
    })?;
    crate::library::write_atomic(jpg, &bytes)?;
    let png = png_if_it_fits(rgb, &jpg.with_extension("png"))?;
    Ok(ExportedJpg {
        path: jpg.to_path_buf(),
        width,
        height,
        quality,
        bytes: bytes.len() as u64,
        png,
        beside_video: None,
    })
}

/// Writes `rgb` as a PNG at `png` when it is at most [`MAX_JPG_BYTES`];
/// otherwise removes `png` (from an earlier export) and returns `None`.
pub fn png_if_it_fits(rgb: &image::RgbImage, png: &Path) -> Result<Option<PathBuf>> {
    use image::ImageEncoder;
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new_with_quality(
        &mut out,
        image::codecs::png::CompressionType::Best,
        image::codecs::png::FilterType::Adaptive,
    )
    .write_image(
        rgb.as_raw(),
        rgb.width(),
        rgb.height(),
        image::ExtendedColorType::Rgb8,
    )
    .map_err(|e| invalid(format!("{}: {e}", png.display())))?;
    if out.len() <= MAX_JPG_BYTES {
        crate::library::write_atomic(png, &out)?;
        Ok(Some(png.to_path_buf()))
    } else {
        let _ = std::fs::remove_file(png);
        Ok(None)
    }
}

/// Scales `img` to cover `width` x `height`, centred (cropping the excess),
/// as the BGRA bytes Krita's 8-bit RGBA layers take.
pub fn cover_bgra(img: &image::DynamicImage, width: u32, height: u32) -> Vec<u8> {
    let fitted = img.resize_to_fill(width, height, image::imageops::FilterType::Lanczos3);
    let mut px = fitted.to_rgba8().into_raw();
    for p in px.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    px
}

#[cfg(test)]
mod tests;
