//! Archive engine: pure-Rust ZIP / 7z / TAR handling, plus a discovered
//! 7-Zip engine as fallback for RAR, ISO, CAB and other formats.
//!
//! Design notes (borrowed from the best existing tools):
//! - PeaZip: convert between formats, hash files, split/join, search/filter.
//! - NanaZip / 7-Zip: modern codecs (Zstd, Brotli, LZ4, PPMd inside 7z/ZIP).
//! - Ziplark: missing-volume naming, verify without writing, damaged-archive
//!   "extract what's readable" behaviour (per-entry failures are collected
//!   instead of aborting the whole job).
//! - HatchZip: refuse/warn before extraction when free disk space is too low
//!   (the UI checks `free_space` against the uncompressed total first).

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{NaiveDateTime, TimeZone, Utc};

pub const CANCELLED: &str = "Operation cancelled";

static TEMP_ROOT: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// Root folder for temporary extraction/preview files.
/// Precedence: explicit setting (GUI Settings) > BETTERWINRAR_TEMP env > OS temp dir.
pub fn temp_root() -> PathBuf {
    if let Ok(guard) = TEMP_ROOT.lock() {
        if let Some(p) = guard.as_ref() {
            return p.clone();
        }
    }
    if let Ok(env) = std::env::var("BETTERWINRAR_TEMP") {
        if !env.trim().is_empty() {
            return PathBuf::from(env.trim());
        }
    }
    std::env::temp_dir()
}

pub fn set_temp_root(path: PathBuf) {
    if let Ok(mut guard) = TEMP_ROOT.lock() {
        *guard = Some(path);
    }
}

pub fn is_cancelled_err(e: &str) -> bool {
    e.contains(CANCELLED)
}

/// Progress reported from long-running archive jobs (always on a worker thread).
#[derive(Debug, Clone)]
pub struct ProgressEvent {
    pub done: u64,
    pub total: u64,
    pub current: String,
}

#[derive(Debug, Clone)]
pub struct EntryInfo {
    pub name: String, // normalised to '/' separators, dirs without trailing '/'
    pub is_dir: bool,
    pub size: u64,    // uncompressed
    pub packed: u64,  // compressed (0 = unknown)
    pub modified: Option<i64>, // unix epoch seconds
    pub crc: Option<u32>,
    pub encrypted: bool,
    pub method: String,
}

impl EntryInfo {
    pub fn file_count_size(&self) -> u64 {
        if self.is_dir { 0 } else { self.size }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveKind {
    Zip,
    SevenZ,
    Tar,
    TarGz,
    TarBz2,
    TarXz,
    TarZst,
    Gz,
    Bz2,
    Xz,
    Zst,
    External, // RAR / ISO / CAB / ... via 7-Zip engine
    Unknown,
}

impl ArchiveKind {
    pub fn label(&self) -> &'static str {
        match self {
            ArchiveKind::Zip => "ZIP",
            ArchiveKind::SevenZ => "7z",
            ArchiveKind::Tar => "TAR",
            ArchiveKind::TarGz => "TAR.GZ",
            ArchiveKind::TarBz2 => "TAR.BZ2",
            ArchiveKind::TarXz => "TAR.XZ",
            ArchiveKind::TarZst => "TAR.ZST",
            ArchiveKind::Gz => "GZ",
            ArchiveKind::Bz2 => "BZ2",
            ArchiveKind::Xz => "XZ",
            ArchiveKind::Zst => "ZST",
            ArchiveKind::External => "Archive (7-Zip engine)",
            ArchiveKind::Unknown => "Unknown",
        }
    }

}

fn lower_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// `foo.001`, `foo.part3.rar` style volume suffix -> true.
fn has_volume_suffix(name: &str) -> bool {
    let lower = name.to_lowercase();
    // .001 / .01 style at the very end
    if let Some(pos) = lower.rfind('.') {
        let tail = &lower[pos + 1..];
        if !tail.is_empty() && tail.len() <= 3 && tail.chars().all(|c| c.is_ascii_digit()) {
            // avoid treating plain numeric extensions of normal files as volumes:
            // require a known archive extension before it, or .001 specifically
            let before = &lower[..pos];
            if before.ends_with(".zip")
                || before.ends_with(".7z")
                || before.ends_with(".rar")
                || before.ends_with(".tar")
                || tail == "001"
                || tail == "0001"
            {
                return true;
            }
        }
    }
    volume_index_part(&lower).is_some()
}

/// Extract N from `.partN.` in a lower-cased name.
fn volume_index_part(lower: &str) -> Option<u64> {
    let pos = lower.find(".part")?;
    let rest = &lower[pos + 5..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    // must be followed by '.' or end
    let after = &rest[digits.len()..];
    if after.is_empty() || after.starts_with('.') {
        digits.parse().ok()
    } else {
        None
    }
}

pub fn kind_of(path: &Path) -> ArchiveKind {
    let name = lower_name(path);
    if has_volume_suffix(&name) {
        // Multi-volume sets of pure formats are handled by the 7-Zip engine
        // (sevenz-rust2 / zip crate don't do multi-disk).
        // Our own generic `.001` splits land here too.
        return ArchiveKind::External;
    }
    for (suffix, kind) in [
        (".tar.gz", ArchiveKind::TarGz),
        (".tar.bz2", ArchiveKind::TarBz2),
        (".tar.xz", ArchiveKind::TarXz),
        (".tar.zst", ArchiveKind::TarZst),
        (".tgz", ArchiveKind::TarGz),
        (".tbz2", ArchiveKind::TarBz2),
        (".txz", ArchiveKind::TarXz),
        (".taz", ArchiveKind::TarGz),
    ] {
        if name.ends_with(suffix) {
            return kind;
        }
    }
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    match ext.to_lowercase().as_str() {
        "zip" | "zipx" | "jar" | "war" | "ear" | "apk" | "ipa" | "whl" | "epub" | "cbz"
        | "cb7" => ArchiveKind::Zip,
        "7z" => ArchiveKind::SevenZ,
        "tar" | "cbt" => ArchiveKind::Tar,
        "gz" => ArchiveKind::Gz,
        "bz2" => ArchiveKind::Bz2,
        "xz" => ArchiveKind::Xz,
        "zst" => ArchiveKind::Zst,
        "rar" | "iso" | "cab" | "wim" | "swm" | "arj" | "lzh" | "lha" | "ace" | "arc"
        | "deb" | "udeb" | "rpm" | "cpio" | "dmg" | "vhd" | "vhd2" | "vhdx" | "z" | "lz4"
        | "br" | "erl" | "001" => ArchiveKind::External,
        _ => {
            // legacy RAR volumes: .r00, .r01 ...
            if ext.len() == 2
                && ext.to_lowercase().starts_with('r')
                && ext[1..].chars().all(|c| c.is_ascii_digit())
            {
                return ArchiveKind::External;
            }
            ArchiveKind::Unknown
        }
    }
}

fn magic_kind(path: &Path) -> Option<ArchiveKind> {
    let mut buf = [0u8; 8];
    let mut f = File::open(path).ok()?;
    if f.read_exact(&mut buf).is_err() {
        // very small / empty file: still try zip empty signature check below fails
        return None;
    }
    if buf.starts_with(b"PK\x03\x04") || buf.starts_with(b"PK\x05\x06") || buf.starts_with(b"PK\x07\x08") {
        return Some(ArchiveKind::Zip);
    }
    if buf[..6] == [0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C] {
        return Some(ArchiveKind::SevenZ);
    }
    if buf[..2] == [0x1F, 0x8B] {
        return Some(ArchiveKind::Gz);
    }
    if buf[..3] == *b"BZh" {
        return Some(ArchiveKind::Bz2);
    }
    if buf[..6] == [0xFD, b'7', b'z', b'X', b'Z', 0x00] {
        return Some(ArchiveKind::Xz);
    }
    if buf[..4] == [0x28, 0xB5, 0x2F, 0xFD] {
        return Some(ArchiveKind::Zst);
    }
    if buf[..7] == *b"Rar!\x1A\x07\x00" || buf[..8] == *b"Rar!\x1A\x07\x01\x00" {
        return Some(ArchiveKind::External);
    }
    if buf[..4] == *b"MSCF" {
        return Some(ArchiveKind::External); // CAB
    }
    // tar: "ustar" at offset 257
    if let Ok(meta) = f.metadata() {
        if meta.len() > 512 {
            use std::io::Seek;
            let mut tbuf = [0u8; 5];
            if f.seek(io::SeekFrom::Start(257)).is_ok() && f.read_exact(&mut tbuf).is_ok() {
                if &tbuf == b"ustar" {
                    return Some(ArchiveKind::Tar);
                }
            }
        }
    }
    None
}

pub fn detect_kind(path: &Path) -> ArchiveKind {
    let k = kind_of(path);
    if k != ArchiveKind::Unknown {
        return k;
    }
    magic_kind(path).unwrap_or(ArchiveKind::Unknown)
}

/// True if the dropped / picked file looks like an archive we can open.
pub fn is_archive_path(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    if detect_kind(path) != ArchiveKind::Unknown {
        return true;
    }
    // Self-extracting .exe with a 7z payload (Ziplark feature): scan first 2 MiB.
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    if ext.eq_ignore_ascii_case("exe") {
        if let Ok(mut f) = File::open(path) {
            let mut buf = vec![0u8; 1024 * 1024];
            if let Ok(n) = f.read(&mut buf) {
                let sig = [0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C];
                if buf[..n].windows(6).any(|w| w == sig) {
                    return true;
                }
            }
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Volume sets
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct VolumeInfo {
    pub parts: Vec<PathBuf>,
    pub missing: Option<String>, // file name we still need
}

/// Scan the containing folder for other volumes of the same set.
pub fn volume_info(path: &Path) -> Option<VolumeInfo> {
    let dir = path.parent()?.to_path_buf();
    let dir = if dir.as_os_str().is_empty() { PathBuf::from(".") } else { dir };
    let name = lower_name(path);

    // scheme A: <base>.partN.<ext>
    if volume_index_part(&name).is_some() {
        let pos = name.find(".part")?;
        let prefix = &name[..pos]; // includes original casing? we compare lowercased
        let ext_after = {
            let rest = &name[pos + 5..];
            let digits_len = rest.chars().take_while(|c| c.is_ascii_digit()).count();
            rest[digits_len..].to_string() // ".rar"
        };
        let mut indexed: Vec<(u64, PathBuf)> = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                let ln = e.file_name().to_string_lossy().to_lowercase();
                if let Some(idx) = volume_index_part(&ln) {
                    if ln.starts_with(&format!("{prefix}.part")) && ln.ends_with(&ext_after) {
                        indexed.push((idx, e.path()));
                    }
                }
            }
        }
        indexed.sort_by_key(|(i, _)| *i);
        if indexed.len() <= 1 {
            return None;
        }
        let max = indexed.last().map(|(i, _)| *i).unwrap_or(0);
        let have: HashSet<u64> = indexed.iter().map(|(i, _)| *i).collect();
        let mut missing = None;
        for i in 1..=max {
            if !have.contains(&i) {
                // reconstruct expected name from the current file's casing
                let cur = path.file_name().unwrap().to_string_lossy();
                let cpos = cur.to_lowercase().find(".part")?;
                missing = Some(format!(
                    "{}.part{}{}",
                    &cur[..cpos],
                    i,
                    &cur[cpos + 5 + cur[cpos + 5..].chars().take_while(|c| c.is_ascii_digit()).count()..]
                ));
                break;
            }
        }
        return Some(VolumeInfo { parts: indexed.into_iter().map(|(_, p)| p).collect(), missing });
    }

    // scheme B: <base>.<ext>.NNN  (e.g. movie.7z.001, archive.zip.001 splits)
    if let Some(pos) = name.rfind('.') {
        let tail = &name[pos + 1..];
        if tail.len() == 3 && tail.chars().all(|c| c.is_ascii_digit()) {
            let base = &name[..pos]; // "movie.7z"
            let mut indexed: Vec<(u64, PathBuf)> = Vec::new();
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for e in rd.flatten() {
                    let ln = e.file_name().to_string_lossy().to_lowercase();
                    if let Some(p2) = ln.rfind('.') {
                        let t2 = &ln[p2 + 1..];
                        if t2.len() == 3 && t2.chars().all(|c| c.is_ascii_digit()) && &ln[..p2] == base {
                            if let Ok(n) = t2.parse::<u64>() {
                                indexed.push((n, e.path()));
                            }
                        }
                    }
                }
            }
            indexed.sort_by_key(|(i, _)| *i);
            if indexed.len() <= 1 {
                return None;
            }
            let max = indexed.last().map(|(i, _)| *i).unwrap_or(0);
            let have: HashSet<u64> = indexed.iter().map(|(i, _)| *i).collect();
            let mut missing = None;
            for i in 1..=max {
                if !have.contains(&i) {
                    let cur = path.file_name().unwrap().to_string_lossy();
                    let cpos = cur.rfind('.')?;
                    missing = Some(format!("{}.{:03}", &cur[..cpos], i));
                    break;
                }
            }
            return Some(VolumeInfo { parts: indexed.into_iter().map(|(_, p)| p).collect(), missing });
        }
    }

    // scheme C: legacy .rar/.r00/.r01
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    let is_legacy = ext == "rar"
        || (ext.len() == 2 && ext.starts_with('r') && ext[1..].chars().all(|c| c.is_ascii_digit()));
    if is_legacy {
        let stem = path.file_stem()?.to_string_lossy().to_lowercase();
        let mut parts = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&dir) {
            let mut found: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    let ln = lower_name(p);
                    let e2 = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
                    p.file_stem().map(|s| s.to_string_lossy().to_lowercase()) == Some(stem.clone())
                        && (e2 == "rar"
                            || (e2.len() == 2 && e2.starts_with('r') && e2[1..].chars().all(|c| c.is_ascii_digit())))
                        && ln != name || p == path
                })
                .collect();
            // ensure given path included even if filter quirks
            if !found.iter().any(|p| p.file_name() == path.file_name()) {
                found.push(path.to_path_buf());
            }
            found.sort();
            parts.append(&mut found);
        }
        if parts.len() > 1 {
            return Some(VolumeInfo { parts, missing: None });
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

pub fn format_bytes(n: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else if v >= 100.0 {
        format!("{v:.0} {}", UNITS[i])
    } else if v >= 10.0 {
        format!("{v:.1} {}", UNITS[i])
    } else {
        format!("{v:.2} {}", UNITS[i])
    }
}

pub fn format_epoch(epoch: i64) -> String {
    match Utc.timestamp_opt(epoch, 0) {
        chrono::LocalResult::Single(dt) => dt.format("%Y-%m-%d %H:%M").to_string(),
        _ => String::new(),
    }
}

fn systime_to_epoch(st: SystemTime) -> Option<i64> {
    st.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs() as i64)
}

pub fn free_space(path: &Path) -> Option<u64> {
    let dir = if path.is_dir() { path } else { path.parent().unwrap_or(path) };
    fs2::free_space(dir).ok()
}

fn copy_progress<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    cancel: &AtomicBool,
    done: &mut u64,
    total: u64,
    current: &str,
    progress: &mut (dyn FnMut(ProgressEvent) + Send),
) -> Result<(), String> {
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.to_string());
        }
        let n = reader.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        writer.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        *done += n as u64;
        progress(ProgressEvent { done: *done, total, current: current.to_string() });
    }
    writer.flush().map_err(|e| e.to_string())?;
    Ok(())
}

/// Join `dest` with an archive entry name, rejecting absolute / parent paths
/// (zip-slip protection).
pub fn safe_join(dest: &Path, entry_name: &str) -> Result<PathBuf, String> {
    let mut out = dest.to_path_buf();
    for comp in Path::new(entry_name).components() {
        match comp {
            Component::Normal(os) => out.push(os),
            Component::CurDir => {}
            _ => return Err(format!("Unsafe entry path: {entry_name}")),
        }
    }
    Ok(out)
}

fn normalise(name: &str) -> String {
    name.replace('\\', "/").trim_start_matches('/').to_string()
}

/// If every file lives under one top-level folder, return that folder prefix.
pub fn smart_prefix(entries: &[EntryInfo]) -> Option<String> {
    let mut top: Option<String> = None;
    let mut has_nested = false;
    for e in entries {
        if e.is_dir && !e.name.contains('/') {
            continue;
        }
        let first = e.name.split('/').next().unwrap_or("");
        if first.is_empty() {
            continue;
        }
        match &top {
            None => top = Some(first.to_string()),
            Some(t) => {
                if t != first {
                    return None;
                }
            }
        }
        if e.name.contains('/') {
            has_nested = true;
        }
    }
    if has_nested {
        top.map(|t| format!("{t}/"))
    } else {
        None
    }
}

fn strip_prefix<'a>(name: &'a str, prefix: &Option<String>) -> &'a str {
    if let Some(p) = prefix {
        if let Some(rest) = name.strip_prefix(p.as_str()) {
            return rest;
        }
    }
    name
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverwritePolicy {
    Overwrite,
    Skip,
}

#[derive(Debug, Clone)]
pub struct ExtractOptions {
    pub password: Option<String>,
    pub smart: bool,
    pub overwrite: OverwritePolicy,
    pub selected: Option<HashSet<String>>, // normalised entry names
}

impl Default for ExtractOptions {
    fn default() -> Self {
        Self {
            password: None,
            smart: false,
            overwrite: OverwritePolicy::Overwrite,
            selected: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ExtractReport {
    pub extracted: usize,
    pub skipped: usize,
    pub failed: Vec<String>,
    pub bytes: u64,
}

fn wanted(name: &str, opts: &ExtractOptions) -> bool {
    match &opts.selected {
        None => true,
        Some(sel) => sel.contains(name),
    }
}

// ---------------------------------------------------------------------------
// Listing
// ---------------------------------------------------------------------------

pub fn list_entries(path: &Path, password: Option<&str>) -> Result<Vec<EntryInfo>, String> {
    let kind = detect_kind(path);
    match kind {
        ArchiveKind::Zip => list_zip(path),
        ArchiveKind::SevenZ => list_7z(path, password),
        ArchiveKind::Tar
        | ArchiveKind::TarGz
        | ArchiveKind::TarBz2
        | ArchiveKind::TarXz
        | ArchiveKind::TarZst => list_tar(path, kind),
        ArchiveKind::Gz | ArchiveKind::Bz2 | ArchiveKind::Xz | ArchiveKind::Zst => {
            Ok(vec![single_entry(path, kind)])
        }
        ArchiveKind::External => list_external(path, password),
        ArchiveKind::Unknown => Err(format!(
            "Unsupported archive format: {}",
            path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
        )),
    }
}

fn list_zip(path: &Path) -> Result<Vec<EntryInfo>, String> {
    use zip::ZipArchive;
    let file = File::open(path).map_err(|e| format!("Cannot open {}: {e}", path.display()))?;
    let mut za = ZipArchive::new(file).map_err(|e| format!("Cannot open ZIP archive: {e}"))?;
    let mut out = Vec::with_capacity(za.len());
    for i in 0..za.len() {
        // by_index_raw: listing must work for AES-encrypted entries without a password
        let f = za.by_index_raw(i).map_err(|e| format!("Cannot read ZIP entry: {e}"))?;
        let name = normalise(f.name()).trim_end_matches('/').to_string();
        if name.is_empty() {
            continue;
        }
        out.push(EntryInfo {
            name,
            is_dir: f.is_dir(),
            size: f.size(),
            packed: f.compressed_size(),
            modified: f
                .last_modified()
                .and_then(|dt| NaiveDateTime::try_from(dt).ok())
                .map(|ndt| ndt.and_utc().timestamp()),
            crc: if f.is_dir() { None } else { Some(f.crc32()) },
            encrypted: f.encrypted(),
            method: format!("{:?}", f.compression()),
        });
    }
    Ok(out)
}

pub fn zip_comment(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let za = zip::ZipArchive::new(file).ok()?;
    let c = za.comment();
    if c.is_empty() {
        None
    } else {
        Some(String::from_utf8_lossy(c).to_string())
    }
}

fn list_7z(path: &Path, password: Option<&str>) -> Result<Vec<EntryInfo>, String> {
    use sevenz_rust2::{ArchiveReader, Password};
    let pwd = password.unwrap_or("");
    let reader = ArchiveReader::open(path, Password::new(pwd))
        .map_err(|e| format!("Cannot open 7z archive: {e} (if it is password-protected, enter the password)"))?;
    let mut methods = Vec::new();
    let mut out = Vec::new();
    for e in reader.archive().files.iter() {
        let name = normalise(&e.name).trim_end_matches('/').to_string();
        if name.is_empty() {
            continue;
        }
        methods.clear();
        let method = if e.has_stream {
            let _ = reader.file_compression_methods(&e.name, &mut methods);
            methods.iter().map(|m| format!("{m:?}")).collect::<Vec<_>>().join("+")
        } else {
            String::new()
        };
        out.push(EntryInfo {
            name,
            is_dir: e.is_directory,
            size: e.size,
            packed: e.compressed_size,
            modified: if e.has_last_modified_date {
                systime_to_epoch(SystemTime::from(e.last_modified_date()))
            } else {
                None
            },
            crc: if e.has_crc { Some(e.crc as u32) } else { None },
            encrypted: false,
            method,
        });
    }
    Ok(out)
}

fn tar_reader(path: &Path, kind: ArchiveKind) -> Result<Box<dyn Read + Send>, String> {
    let file = File::open(path).map_err(|e| format!("Cannot open {}: {e}", path.display()))?;
    Ok(match kind {
        ArchiveKind::Tar => Box::new(file),
        ArchiveKind::TarGz => Box::new(flate2::read::GzDecoder::new(file)),
        ArchiveKind::TarBz2 => Box::new(bzip2::read::BzDecoder::new(file)),
        ArchiveKind::TarXz => Box::new(xz2::read::XzDecoder::new(file)),
        ArchiveKind::TarZst => Box::new(
            zstd::stream::read::Decoder::new(file).map_err(|e| e.to_string())?,
        ),
        _ => Box::new(file),
    })
}

fn list_tar(path: &Path, kind: ArchiveKind) -> Result<Vec<EntryInfo>, String> {
    let reader = tar_reader(path, kind)?;
    let mut archive = tar::Archive::new(reader);
    let mut out = Vec::new();
    for entry in archive.entries().map_err(|e| format!("Cannot read TAR archive: {e}"))? {
        let e = entry.map_err(|e| format!("Cannot read TAR entry: {e}"))?;
        let p = e.path().map_err(|e| e.to_string())?;
        let name = normalise(&p.to_string_lossy()).trim_end_matches('/').to_string();
        if name.is_empty() {
            continue;
        }
        let header = e.header();
        let is_dir = header.entry_type().is_dir();
        out.push(EntryInfo {
            name,
            is_dir,
            size: if is_dir { 0 } else { header.size().unwrap_or(0) },
            packed: 0,
            modified: {
                let m = header.mtime().unwrap_or(0);
                if m > 0 { Some(m as i64) } else { None }
            },
            crc: None,
            encrypted: false,
            method: String::new(),
        });
    }
    Ok(out)
}

/// Original filename stored in a gzip header (FNAME), basename only.
fn gzip_original_name(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut dec = flate2::read::GzDecoder::new(file);
    let mut byte = [0u8; 1];
    if dec.read(&mut byte).is_err() {
        return None;
    }
    let raw = dec.header()?.filename()?.to_vec();
    let name = String::from_utf8_lossy(&raw).to_string();
    let base = name.rsplit(['/', '\\']).next().unwrap_or("").trim().to_string();
    if base.is_empty() || base == "." || base == ".." {
        None
    } else {
        Some(base)
    }
}

fn single_entry(path: &Path, kind: ArchiveKind) -> EntryInfo {
    if kind == ArchiveKind::Gz {
        if let Some(name) = gzip_original_name(path) {
            return EntryInfo {
                name,
                is_dir: false,
                size: 0,
                packed: std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
                modified: std::fs::metadata(path).ok().and_then(|m| m.modified().ok()).and_then(systime_to_epoch),
                crc: None,
                encrypted: false,
                method: kind.label().to_string(),
            };
        }
    }
    let fname = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "output".into());
    let lower = fname.to_lowercase();
    let stripped = ["tar.gz", "tar.bz2", "tar.xz", "tar.zst", "tgz", "tbz2", "txz"]
        .iter()
        .find_map(|suf| {
            lower
                .strip_suffix(suf)
                .map(|b| fname[..b.len()].to_string())
        })
        .or_else(|| {
            path.file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| fname.clone());
    let name = if stripped.is_empty() { "output".to_string() } else { stripped };
    EntryInfo {
        name,
        is_dir: false,
        size: 0,
        packed: std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
        modified: std::fs::metadata(path).ok().and_then(|m| m.modified().ok()).and_then(systime_to_epoch),
        crc: None,
        encrypted: false,
        method: kind.label().to_string(),
    }
}

// ---------------------------------------------------------------------------
// External 7-Zip engine (RAR / ISO / CAB / multi-volume / SFX ...)
// ---------------------------------------------------------------------------

pub fn find_external_engine() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("BETTERWINRAR_7Z") {
        let pb = PathBuf::from(&p);
        // An explicitly configured engine path is authoritative: if it
        // is set but the file is missing, report no engine rather than
        // silently falling back to some other 7z.exe on the system.
        return if pb.is_file() { Some(pb) } else { None };
    }
    // next to our own exe (portable bundle)
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for name in ["7z.exe", "7zz", "7z"] {
                let cand = dir.join(name);
                if cand.is_file() {
                    return Some(cand);
                }
            }
            let cand = dir.join("7-Zip").join("7z.exe");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    // PATH
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for name in ["7z.exe", "7zz", "7z", "7za"] {
                let cand = dir.join(name);
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }
    // well-known install locations (Windows)
    for pf in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Ok(base) = std::env::var(pf) {
            for sub in [Path::new("7-Zip").join("7z.exe"), Path::new("WinRAR").join("7z.exe")] {
                let cand = PathBuf::from(&base).join(sub);
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }
    None
}

fn engine_missing_msg() -> String {
    "This format (RAR / ISO / multi-volume / …) needs the free 7-Zip engine. \
     BetterWinRAR can install it for you (Options menu -> Install 7-Zip engine...), \
     or install 7-Zip from 7-zip.org, or put 7z.exe next to BetterWinRAR.exe, \
     or set the BETTERWINRAR_7Z environment variable. ZIP, 7z and TAR work \
     with zero external dependencies."
        .to_string()
}

/// Prevent a console window from appearing for child console processes
/// (7z.exe, powershell.exe) when BetterWinRAR runs as a GUI app.
pub fn hide_child_console(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

fn run_engine_capture(engine: &Path, args: &[std::ffi::OsString]) -> Result<String, String> {
    let mut cmd = Command::new(engine);
    cmd.args(args);
    cmd.stdin(std::process::Stdio::null());
    hide_child_console(&mut cmd);
    let out = cmd
        .output()
        .map_err(|e| format!("Cannot run {}: {e}", engine.display()))?;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        let tail: Vec<&str> = text.lines().chain(err.lines()).filter(|l| !l.trim().is_empty()).collect();
        let msg = tail.iter().rev().take(4).rev().cloned().collect::<Vec<_>>().join("\n");
        return Err(if msg.is_empty() { format!("7-Zip failed ({})", out.status) } else { msg });
    }
    Ok(text)
}

fn parse_7z_long_listing(text: &str) -> Vec<EntryInfo> {
    // sections are separated by blank lines; skip everything up to the dashed line
    let mut blocks: Vec<Vec<(String, String)>> = Vec::new();
    let mut cur: Vec<(String, String)> = Vec::new();
    let mut seen_separator = false;
    for line in text.lines() {
        if !seen_separator {
            if line.starts_with("---") {
                seen_separator = true;
            }
            continue;
        }
        if line.trim().is_empty() {
            if !cur.is_empty() {
                blocks.push(std::mem::take(&mut cur));
            }
            continue;
        }
        if let Some((k, v)) = line.split_once(" = ") {
            cur.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    if !cur.is_empty() {
        blocks.push(cur);
    }
    let mut out = Vec::new();
    for block in blocks {
        let get = |key: &str| block.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
        let Some(p) = get("Path") else { continue };
        let is_dir = get("Folder").as_deref() == Some("+")
            || get("Attributes").map(|a| a.to_lowercase().contains('d')).unwrap_or(false) && get("Size").is_none();
        let name = normalise(&p).trim_end_matches('/').to_string();
        if name.is_empty() {
            continue;
        }
        let size: u64 = get("Size").and_then(|s| s.parse().ok()).unwrap_or(0);
        let packed: u64 = get("Packed Size").and_then(|s| s.parse().ok()).unwrap_or(0);
        let modified = get("Modified").and_then(|s| {
            for fmt in ["%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%d %H-%M-%S"] {
                if let Ok(dt) = NaiveDateTime::parse_from_str(&s, fmt) {
                    return Some(dt.and_utc().timestamp());
                }
            }
            None
        });
        let crc = get("CRC").and_then(|s| u32::from_str_radix(s.trim(), 16).ok());
        out.push(EntryInfo {
            name,
            is_dir,
            size,
            packed,
            modified,
            crc,
            encrypted: get("Encrypted").as_deref() == Some("+"),
            method: get("Method").unwrap_or_default(),
        });
    }
    out
}

fn list_external(path: &Path, password: Option<&str>) -> Result<Vec<EntryInfo>, String> {
    let engine = find_external_engine().ok_or_else(engine_missing_msg)?;
    let mut args: Vec<std::ffi::OsString> = vec![
        "l".into(),
        "-slt".into(),
        "-sccUTF-8".into(),
    ];
    // Always pass a password (possibly empty) so 7-Zip fails fast on
    // encrypted archives instead of prompting on stdin - which, from a
    // GUI process with no console, hangs forever.
    args.push(format!("-p{}", password.unwrap_or("")).into());
    args.push("--".into());
    args.push(path.as_os_str().into());
    let text = run_engine_capture(&engine, &args)?;
    let entries = parse_7z_long_listing(&text);
    if entries.is_empty() {
        return Err("7-Zip could not list this archive (wrong password, missing volume or unsupported format)".into());
    }
    Ok(entries)
}

// ---------------------------------------------------------------------------
// Extraction
// ---------------------------------------------------------------------------

pub fn extract_archive(
    path: &Path,
    dest: &Path,
    opts: &ExtractOptions,
    cancel: &AtomicBool,
    progress: &mut (dyn FnMut(ProgressEvent) + Send),
) -> Result<ExtractReport, String> {
    std::fs::create_dir_all(dest).map_err(|e| format!("Cannot create {}: {e}", dest.display()))?;
    let entries = list_entries(path, opts.password.as_deref())?;
    let total: u64 = entries.iter().map(|e| e.file_count_size()).sum();
    let total = if total == 0 {
        std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
    } else {
        total
    };
    let strip = if opts.smart { smart_prefix(&entries) } else { None };
    let kind = detect_kind(path);
    match kind {
        ArchiveKind::Zip => extract_zip(path, dest, opts, &strip, total, cancel, progress),
        ArchiveKind::SevenZ => extract_7z(path, dest, opts, &strip, total, cancel, progress),
        ArchiveKind::Tar
        | ArchiveKind::TarGz
        | ArchiveKind::TarBz2
        | ArchiveKind::TarXz
        | ArchiveKind::TarZst => extract_tar(path, kind, dest, opts, &strip, total, cancel, progress),
        ArchiveKind::Gz | ArchiveKind::Bz2 | ArchiveKind::Xz | ArchiveKind::Zst => {
            extract_single(path, kind, dest, opts, &strip, total, cancel, progress)
        }
        ArchiveKind::External => extract_external(path, dest, opts, &strip, &entries, total, cancel, progress),
        ArchiveKind::Unknown => Err("Unsupported archive format".into()),
    }
}

fn set_mtime(path: &Path, epoch: Option<i64>) {
    if let Some(t) = epoch {
        if t >= 0 {
            let st = UNIX_EPOCH + Duration::from_secs(t as u64);
            let _ = std::fs::set_times(path, std::fs::FileTimes::new().set_modified(st));
        }
    }
}

fn extract_zip(
    path: &Path,
    dest: &Path,
    opts: &ExtractOptions,
    strip: &Option<String>,
    total: u64,
    cancel: &AtomicBool,
    progress: &mut (dyn FnMut(ProgressEvent) + Send),
) -> Result<ExtractReport, String> {
    use zip::ZipArchive;
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mut za = ZipArchive::new(file).map_err(|e| format!("Cannot open ZIP: {e}"))?;
    let mut report = ExtractReport::default();
    let mut done = 0u64;
    let pwd = opts.password.clone().unwrap_or_default();
    for i in 0..za.len() {
        let (raw_name, is_dir, encrypted, mtime) = {
            let f = za.by_index_raw(i).map_err(|e| e.to_string())?;
            (
                normalise(f.name()),
                f.is_dir(),
                f.encrypted(),
                f.last_modified()
                    .and_then(|dt| NaiveDateTime::try_from(dt).ok())
                    .map(|ndt| ndt.and_utc().timestamp()),
            )
        };
        let lookup = raw_name.trim_end_matches('/').to_string();
        if !wanted(&lookup, opts) {
            continue;
        }
        let effective = strip_prefix(&lookup, strip).to_string();
        if effective.is_empty() {
            continue;
        }
        let out_path = match safe_join(dest, &effective) {
            Ok(p) => p,
            Err(e) => {
                report.failed.push(e);
                continue;
            }
        };
        if is_dir {
            let _ = std::fs::create_dir_all(&out_path);
            continue;
        }
        if out_path.exists() && opts.overwrite == OverwritePolicy::Skip {
            report.skipped += 1;
            continue;
        }
        if let Some(parent) = out_path.parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                report.failed.push(format!("{lookup}: {e}"));
                continue;
            }
        }
        let entry = if encrypted || opts.password.is_some() {
            za.by_index_decrypt(i, pwd.as_bytes())
        } else {
            za.by_index(i)
        };
        let mut entry = match entry {
            Ok(e) => e,
            Err(e) => {
                report.failed.push(format!("{lookup}: {e}"));
                continue;
            }
        };
        progress(ProgressEvent { done, total, current: lookup.clone() });
        let mut out_file = match File::create(&out_path) {
            Ok(f) => f,
            Err(e) => {
                report.failed.push(format!("{lookup}: {e}"));
                continue;
            }
        };
        match copy_progress(&mut entry, &mut out_file, cancel, &mut done, total, &lookup, progress) {
            Ok(()) => {
                drop(out_file);
                set_mtime(&out_path, mtime);
                report.extracted += 1;
                report.bytes += 0; // bytes tracked via done below
            }
            Err(e) => {
                drop(out_file);
                if is_cancelled_err(&e) {
                    return Err(CANCELLED.to_string());
                }
                report.failed.push(format!("{lookup}: {e}"));
            }
        }
    }
    report.bytes = done;
    Ok(report)
}

fn extract_7z(
    path: &Path,
    dest: &Path,
    opts: &ExtractOptions,
    strip: &Option<String>,
    total: u64,
    cancel: &AtomicBool,
    progress: &mut (dyn FnMut(ProgressEvent) + Send),
) -> Result<ExtractReport, String> {
    use sevenz_rust2::{ArchiveReader, Password};
    let pwd = opts.password.clone().unwrap_or_default();
    let mut reader = ArchiveReader::open(path, Password::new(&pwd))
        .map_err(|e| format!("Cannot open 7z archive: {e}"))?;
    let mut report = ExtractReport::default();
    let mut done = 0u64;
    let dest_buf = dest.to_path_buf();
    let strip_clone = strip.clone();
    let selected = opts.selected.clone();
    let overwrite = opts.overwrite;
    let mut aborted = false;
    let result = reader.for_each_entries(|entry, reader| {
        let raw = normalise(&entry.name);
        let lookup = raw.trim_end_matches('/').to_string();
        if lookup.is_empty() {
            return Ok(true);
        }
        if let Some(sel) = &selected {
            if !sel.contains(&lookup) {
                let _ = io::copy(&mut *reader, &mut io::sink());
                return Ok(true);
            }
        }
        let effective = strip_prefix(&lookup, &strip_clone).to_string();
        if effective.is_empty() {
            let _ = io::copy(&mut *reader, &mut io::sink());
            return Ok(true);
        }
        let out_path = match safe_join(&dest_buf, &effective) {
            Ok(p) => p,
            Err(e) => {
                report.failed.push(e);
                let _ = io::copy(&mut *reader, &mut io::sink());
                return Ok(true);
            }
        };
        if entry.is_directory {
            let _ = std::fs::create_dir_all(&out_path);
            return Ok(true);
        }
        if out_path.exists() && overwrite == OverwritePolicy::Skip {
            report.skipped += 1;
            let _ = io::copy(&mut *reader, &mut io::sink());
            return Ok(true);
        }
        if let Some(parent) = out_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        progress(ProgressEvent { done, total, current: lookup.clone() });
        let mut out_file = match File::create(&out_path) {
            Ok(f) => f,
            Err(e) => {
                report.failed.push(format!("{lookup}: {e}"));
                let _ = io::copy(&mut *reader, &mut io::sink());
                return Ok(true);
            }
        };
        let mut buf = vec![0u8; 64 * 1024];
        let mut entry_failed: Option<String> = None;
        loop {
            if cancel.load(Ordering::Relaxed) {
                aborted = true;
                break;
            }
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if let Err(e) = out_file.write_all(&buf[..n]) {
                        entry_failed = Some(e.to_string());
                        break;
                    }
                    done += n as u64;
                    progress(ProgressEvent { done, total, current: lookup.clone() });
                }
                Err(e) => {
                    entry_failed = Some(e.to_string());
                    break;
                }
            }
        }
        drop(out_file);
        if aborted {
            return Ok(false);
        }
        if let Some(e) = entry_failed {
            report.failed.push(format!("{lookup}: {e}"));
        } else {
            if entry.has_last_modified_date {
                set_mtime(&out_path, systime_to_epoch(SystemTime::from(entry.last_modified_date())));
            }
            report.extracted += 1;
        }
        Ok(true)
    });
    if cancel.load(Ordering::Relaxed) || aborted {
        return Err(CANCELLED.to_string());
    }
    result.map_err(|e| e.to_string())?;
    report.bytes = done;
    Ok(report)
}

fn extract_tar(
    path: &Path,
    kind: ArchiveKind,
    dest: &Path,
    opts: &ExtractOptions,
    strip: &Option<String>,
    total: u64,
    cancel: &AtomicBool,
    progress: &mut (dyn FnMut(ProgressEvent) + Send),
) -> Result<ExtractReport, String> {
    let reader = tar_reader(path, kind)?;
    let mut archive = tar::Archive::new(reader);
    let mut report = ExtractReport::default();
    let mut done = 0u64;
    let mut entries = archive.entries().map_err(|e| e.to_string())?;
    while let Some(entry) = entries.next() {
        let mut entry = match entry {
            Ok(e) => e,
            Err(e) => {
                if cancel.load(Ordering::Relaxed) {
                    return Err(CANCELLED.to_string());
                }
                report.failed.push(format!("(unreadable TAR entry): {e}"));
                break;
            }
        };
        let header = entry.header().clone();
        let raw_path = entry.path().map_err(|e| e.to_string())?.to_string_lossy().to_string();
        let lookup = normalise(&raw_path).trim_end_matches('/').to_string();
        if lookup.is_empty() || !wanted(&lookup, opts) {
            continue;
        }
        let effective = strip_prefix(&lookup, strip).to_string();
        if effective.is_empty() {
            continue;
        }
        let out_path = match safe_join(dest, &effective) {
            Ok(p) => p,
            Err(e) => {
                report.failed.push(e);
                continue;
            }
        };
        let is_dir = header.entry_type().is_dir();
        if is_dir {
            let _ = std::fs::create_dir_all(&out_path);
            continue;
        }
        // symlinks/hardlinks: refuse to follow them out of the destination
        let et = header.entry_type();
        if et.is_symlink() || et.is_hard_link() {
            report.failed.push(format!("{lookup}: links are not extracted for safety"));
            continue;
        }
        if out_path.exists() && opts.overwrite == OverwritePolicy::Skip {
            report.skipped += 1;
            continue;
        }
        if let Some(parent) = out_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        progress(ProgressEvent { done, total, current: lookup.clone() });
        let mut out_file = match File::create(&out_path) {
            Ok(f) => f,
            Err(e) => {
                report.failed.push(format!("{lookup}: {e}"));
                continue;
            }
        };
        match copy_progress(&mut entry, &mut out_file, cancel, &mut done, total, &lookup, progress) {
            Ok(()) => {
                drop(out_file);
                let m = header.mtime().unwrap_or(0);
                if m > 0 {
                    set_mtime(&out_path, Some(m as i64));
                }
                report.extracted += 1;
            }
            Err(e) => {
                drop(out_file);
                if is_cancelled_err(&e) {
                    return Err(CANCELLED.to_string());
                }
                report.failed.push(format!("{lookup}: {e}"));
            }
        }
    }
    report.bytes = done;
    Ok(report)
}

fn single_decoder(path: &Path, kind: ArchiveKind) -> Result<Box<dyn Read + Send>, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    Ok(match kind {
        ArchiveKind::Gz => Box::new(flate2::read::GzDecoder::new(file)),
        ArchiveKind::Bz2 => Box::new(bzip2::read::BzDecoder::new(file)),
        ArchiveKind::Xz => Box::new(xz2::read::XzDecoder::new(file)),
        ArchiveKind::Zst => Box::new(zstd::stream::read::Decoder::new(file).map_err(|e| e.to_string())?),
        _ => Box::new(file),
    })
}

fn extract_single(
    path: &Path,
    kind: ArchiveKind,
    dest: &Path,
    opts: &ExtractOptions,
    strip: &Option<String>,
    total: u64,
    cancel: &AtomicBool,
    progress: &mut (dyn FnMut(ProgressEvent) + Send),
) -> Result<ExtractReport, String> {
    let entry = single_entry(path, kind);
    if !wanted(&entry.name, opts) {
        return Ok(ExtractReport::default());
    }
    let effective = strip_prefix(&entry.name, strip);
    let out_path = safe_join(dest, effective)?;
    if out_path.exists() && opts.overwrite == OverwritePolicy::Skip {
        return Ok(ExtractReport { skipped: 1, ..Default::default() });
    }
    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut decoder = single_decoder(path, kind)?;
    let mut out_file = File::create(&out_path).map_err(|e| e.to_string())?;
    let mut done = 0u64;
    copy_progress(&mut decoder, &mut out_file, cancel, &mut done, total, &entry.name, progress)?;
    Ok(ExtractReport { extracted: 1, skipped: 0, failed: vec![], bytes: done })
}

fn extract_external(
    path: &Path,
    dest: &Path,
    opts: &ExtractOptions,
    strip: &Option<String>,
    entries: &[EntryInfo],
    total: u64,
    cancel: &AtomicBool,
    progress: &mut (dyn FnMut(ProgressEvent) + Send),
) -> Result<ExtractReport, String> {
    let engine = find_external_engine().ok_or_else(engine_missing_msg)?;
    let mut args: Vec<std::ffi::OsString> = vec![
        "x".into(),
        "-y".into(),
        if opts.overwrite == OverwritePolicy::Skip { "-aos".into() } else { "-aoa".into() },
        format!("-o{}", dest.display()).into(),
    ];
    // Always pass -p (empty when unknown): prevents 7-Zip from blocking
    // on an interactive password prompt when run headless from the GUI.
    args.push(format!("-p{}", opts.password.as_deref().unwrap_or("")).into());
    args.push("--".into());
    args.push(path.as_os_str().into());
    if let Some(sel) = &opts.selected {
        for name in sel.iter() {
            args.push(name.as_str().into());
        }
    }
    let mut cmd = Command::new(&engine);
    cmd.args(&args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    hide_child_console(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Cannot run {}: {e}", engine.display()))?;
    let (tx, rx) = mpsc::channel::<String>();
    if let Some(out) = child.stdout.take() {
        let tx2 = tx.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().flatten() {
                if tx2.send(line).is_err() {
                    break;
                }
            }
        });
    }
    if let Some(err) = child.stderr.take() {
        let tx3 = tx.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(err).lines().flatten() {
                if tx3.send(format!("ERR {line}")).is_err() {
                    break;
                }
            }
        });
    }
    drop(tx);
    let mut last_lines: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut done = 0u64;
    let status = loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(line) => {
                let trimmed = line.trim().to_string();
                if trimmed.ends_with('%') {
                    if let Ok(pct) = trimmed.trim_end_matches('%').trim().parse::<u64>() {
                        done = total.saturating_mul(pct.min(100)) / 100;
                    }
                }
                if !trimmed.is_empty() {
                    current = trimmed.clone();
                    last_lines.push(trimmed);
                    if last_lines.len() > 8 {
                        last_lines.remove(0);
                    }
                }
                progress(ProgressEvent { done, total, current: current.clone() });
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if cancel.load(Ordering::Relaxed) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(CANCELLED.to_string());
                }
                match child.try_wait() {
                    Ok(Some(s)) => break s,
                    Ok(None) => continue,
                    Err(e) => return Err(e.to_string()),
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => match child.wait() {
                Ok(s) => break s,
                Err(e) => return Err(e.to_string()),
            },
        }
    };
    while let Ok(line) = rx.try_recv() {
        let t = line.trim().to_string();
        if !t.is_empty() {
            last_lines.push(t);
        }
    }
    if !status.success() {
        let tail = last_lines.iter().rev().take(5).rev().cloned().collect::<Vec<_>>().join("\n");
        return Err(format!("7-Zip extraction failed:\n{tail}"));
    }
    // smart extraction: lift single top folder's contents into dest
    if let Some(prefix) = strip {
        let top = prefix.trim_end_matches('/');
        let src_dir = dest.join(top);
        if src_dir.is_dir() {
            if let Ok(rd) = std::fs::read_dir(&src_dir) {
                for e in rd.flatten() {
                    let to = dest.join(e.file_name());
                    if to.exists() {
                        if to.is_dir() {
                            let _ = std::fs::remove_dir_all(&to);
                        } else {
                            let _ = std::fs::remove_file(&to);
                        }
                    }
                    let _ = std::fs::rename(e.path(), &to);
                }
            }
            let _ = std::fs::remove_dir(&src_dir);
        }
    }
    let files: usize = entries.iter().filter(|e| !e.is_dir).count();
    Ok(ExtractReport { extracted: files, skipped: 0, failed: vec![], bytes: total })
}

// ---------------------------------------------------------------------------
// Test / verify (decompress to sink, write nothing)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct TestReport {
    pub checked: usize,
    pub bad: Vec<String>,
}

pub fn test_archive(
    path: &Path,
    password: Option<&str>,
    cancel: &AtomicBool,
    progress: &mut (dyn FnMut(ProgressEvent) + Send),
) -> Result<TestReport, String> {
    let entries = list_entries(path, password)?;
    let kind = detect_kind(path);
    let total: u64 = entries.iter().map(|e| e.file_count_size()).sum();
    let mut report = TestReport::default();
    let mut done = 0u64;
    match kind {
        ArchiveKind::Zip => {
            use zip::ZipArchive;
            let file = File::open(path).map_err(|e| e.to_string())?;
            let mut za = ZipArchive::new(file).map_err(|e| format!("Cannot open ZIP: {e}"))?;
            let pwd = password.unwrap_or("").to_string();
            for i in 0..za.len() {
                if cancel.load(Ordering::Relaxed) {
                    return Err(CANCELLED.to_string());
                }
                let (name, encrypted) = {
                    let f = za.by_index_raw(i).map_err(|e| e.to_string())?;
                    (normalise(f.name()), f.encrypted())
                };
                if name.ends_with('/') {
                    continue;
                }
                let mut entry = if encrypted || !pwd.is_empty() {
                    za.by_index_decrypt(i, pwd.as_bytes())
                } else {
                    za.by_index(i)
                };
                match &mut entry {
                    Ok(e) => {
                        let mut sink = io::sink();
                        match copy_progress(e, &mut sink, cancel, &mut done, total, &name, progress) {
                            Ok(()) => report.checked += 1,
                            Err(err) => {
                                if is_cancelled_err(&err) {
                                    return Err(CANCELLED.to_string());
                                }
                                report.bad.push(format!("{name}: {err}"));
                            }
                        }
                    }
                    Err(e) => report.bad.push(format!("{name}: {e}")),
                }
            }
        }
        ArchiveKind::SevenZ => {
            use sevenz_rust2::{ArchiveReader, Password};
            let mut reader = ArchiveReader::open(path, Password::new(password.unwrap_or("")))
                .map_err(|e| format!("Cannot open 7z archive: {e}"))?;
            let mut aborted = false;
            let res = reader.for_each_entries(|entry, rdr| {
                if entry.is_directory {
                    return Ok(true);
                }
                let name = normalise(&entry.name);
                let mut buf = vec![0u8; 64 * 1024];
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        aborted = true;
                        return Ok(false);
                    }
                    match rdr.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            done += n as u64;
                            progress(ProgressEvent { done, total, current: name.clone() });
                        }
                        Err(e) => {
                            report.bad.push(format!("{name}: {e}"));
                            break;
                        }
                    }
                }
                report.checked += 1;
                Ok(true)
            });
            if aborted || cancel.load(Ordering::Relaxed) {
                return Err(CANCELLED.to_string());
            }
            res.map_err(|e| e.to_string())?;
        }
        ArchiveKind::Tar
        | ArchiveKind::TarGz
        | ArchiveKind::TarBz2
        | ArchiveKind::TarXz
        | ArchiveKind::TarZst => {
            let reader = tar_reader(path, kind)?;
            let mut archive = tar::Archive::new(reader);
            let mut entries = archive.entries().map_err(|e| e.to_string())?;
            while let Some(entry) = entries.next() {
                if cancel.load(Ordering::Relaxed) {
                    return Err(CANCELLED.to_string());
                }
                let mut entry = match entry {
                    Ok(e) => e,
                    Err(e) => {
                        report.bad.push(format!("(unreadable TAR entry): {e}"));
                        break;
                    }
                };
                if entry.header().entry_type().is_dir() {
                    continue;
                }
                let name = entry.path().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
                let mut sink = io::sink();
                match copy_progress(&mut entry, &mut sink, cancel, &mut done, total, &name, progress) {
                    Ok(()) => report.checked += 1,
                    Err(err) => {
                        if is_cancelled_err(&err) {
                            return Err(CANCELLED.to_string());
                        }
                        report.bad.push(format!("{name}: {err}"));
                    }
                }
            }
        }
        ArchiveKind::Gz | ArchiveKind::Bz2 | ArchiveKind::Xz | ArchiveKind::Zst => {
            let mut dec = single_decoder(path, kind)?;
            let mut sink = io::sink();
            copy_progress(&mut dec, &mut sink, cancel, &mut done, total, "stream", progress)?;
            report.checked = 1;
        }
        ArchiveKind::External => {
            let engine = find_external_engine().ok_or_else(engine_missing_msg)?;
            let mut args: Vec<std::ffi::OsString> = vec!["t".into()];
            args.push(format!("-p{}", password.unwrap_or("")).into());
            args.push("--".into());
            args.push(path.as_os_str().into());
            let mut cmd = Command::new(&engine);
            cmd.args(&args);
            hide_child_console(&mut cmd);
            let out = cmd.output().map_err(|e| e.to_string())?;
            let text = String::from_utf8_lossy(&out.stdout).to_string();
            if out.status.success() && text.contains("Everything is Ok") {
                report.checked = entries.iter().filter(|e| !e.is_dir).count();
            } else {
                report.bad.push(text.lines().rev().take(4).collect::<Vec<_>>().join("\n"));
            }
        }
        ArchiveKind::Unknown => return Err("Unsupported archive format".into()),
    }
    Ok(report)
}

// ---------------------------------------------------------------------------
// Creation
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateFormat {
    Zip,
    SevenZ,
    Tar,
    TarGz,
    TarBz2,
    TarXz,
    TarZst,
}

impl CreateFormat {
    pub fn extension(&self) -> &'static str {
        match self {
            CreateFormat::Zip => "zip",
            CreateFormat::SevenZ => "7z",
            CreateFormat::Tar => "tar",
            CreateFormat::TarGz => "tar.gz",
            CreateFormat::TarBz2 => "tar.bz2",
            CreateFormat::TarXz => "tar.xz",
            CreateFormat::TarZst => "tar.zst",
        }
    }
    pub fn label(&self) -> &'static str {
        match self {
            CreateFormat::Zip => "ZIP",
            CreateFormat::SevenZ => "7z",
            CreateFormat::Tar => "TAR",
            CreateFormat::TarGz => "TAR.GZ",
            CreateFormat::TarBz2 => "TAR.BZ2",
            CreateFormat::TarXz => "TAR.XZ",
            CreateFormat::TarZst => "TAR.ZST",
        }
    }
    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext.to_lowercase().as_str() {
            "zip" => Some(Self::Zip),
            "7z" => Some(Self::SevenZ),
            "tar" => Some(Self::Tar),
            "gz" | "tgz" => Some(Self::TarGz),
            "bz2" => Some(Self::TarBz2),
            "xz" => Some(Self::TarXz),
            "zst" => Some(Self::TarZst),
            _ => None,
        }
    }
    pub fn all() -> [Self; 7] {
        [Self::Zip, Self::SevenZ, Self::Tar, Self::TarGz, Self::TarBz2, Self::TarXz, Self::TarZst]
    }
}

#[derive(Debug, Clone)]
pub struct CreateOptions {
    pub format: CreateFormat,
    pub level: u8, // 0 = store, 1 = fast, 5 = normal, 9 = maximum
    pub password: Option<String>,
    pub comment: String,
}

impl Default for CreateOptions {
    fn default() -> Self {
        Self { format: CreateFormat::Zip, level: 5, password: None, comment: String::new() }
    }
}

#[derive(Debug, Clone, Default)]
pub struct CreateReport {
    pub entries: usize,
    pub bytes_in: u64,
    pub bytes_out: u64,
}

/// (source path, archive name, is_dir) for every file/dir under `inputs`.
pub fn collect_inputs(inputs: &[PathBuf]) -> Result<Vec<(PathBuf, String, bool)>, String> {
    let mut out = Vec::new();
    for input in inputs {
        let base = input
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .ok_or_else(|| format!("{}: cannot use a root path", input.display()))?;
        if input.is_dir() {
            out.push((input.clone(), base.clone(), true));
            collect_dir(input, &base, &mut out)?;
        } else if input.is_file() {
            out.push((input.clone(), base, false));
        } else {
            return Err(format!("{}: not found", input.display()));
        }
    }
    out.sort_by(|a, b| a.1.cmp(&b.1));
    Ok(out)
}

fn collect_dir(dir: &Path, arc_prefix: &str, out: &mut Vec<(PathBuf, String, bool)>) -> Result<(), String> {
    let mut items: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .flatten()
        .map(|e| e.path())
        .collect();
    items.sort();
    for item in items {
        let name = item.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let arc = format!("{arc_prefix}/{name}");
        if item.is_dir() {
            out.push((item.clone(), arc.clone(), true));
            collect_dir(&item, &arc, out)?;
        } else if item.is_file() {
            out.push((item, arc, false));
        }
    }
    Ok(())
}

pub fn create_archive(
    inputs: &[PathBuf],
    dest: &Path,
    opts: &CreateOptions,
    cancel: &AtomicBool,
    progress: &mut (dyn FnMut(ProgressEvent) + Send),
) -> Result<CreateReport, String> {
    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| format!("Cannot create {}: {e}", parent.display()))?;
        }
    }
    let collected = collect_inputs(inputs)?;
    let total_in: u64 = collected
        .iter()
        .filter(|(_, _, is_dir)| !is_dir)
        .map(|(p, _, _)| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0))
        .sum();
    let result = match opts.format {
        CreateFormat::Zip => create_zip(&collected, dest, opts, total_in, cancel, progress),
        CreateFormat::SevenZ => create_7z(&collected, dest, opts, total_in, cancel, progress),
        CreateFormat::Tar
        | CreateFormat::TarGz
        | CreateFormat::TarBz2
        | CreateFormat::TarXz
        | CreateFormat::TarZst => {
            create_tar(&collected, dest, opts, total_in, cancel, progress)
        }
    };
    if let Err(e) = &result {
        if is_cancelled_err(e) {
            let _ = std::fs::remove_file(dest);
        }
    }
    result
}

fn create_zip(
    collected: &[(PathBuf, String, bool)],
    dest: &Path,
    opts: &CreateOptions,
    total_in: u64,
    cancel: &AtomicBool,
    progress: &mut (dyn FnMut(ProgressEvent) + Send),
) -> Result<CreateReport, String> {
    use zip::write::FileOptions;
    use zip::{CompressionMethod, ZipWriter};
    let file = File::create(dest).map_err(|e| format!("Cannot create {}: {e}", dest.display()))?;
    let mut writer = ZipWriter::new(file);
    let mut done = 0u64;
    let mut count = 0usize;
    let method = if opts.level == 0 {
        CompressionMethod::Stored
    } else {
        CompressionMethod::Deflated
    };
    for (src, arc, is_dir) in collected {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.to_string());
        }
        if *is_dir {
            let dir_name = format!("{}/", arc.trim_end_matches('/'));
            writer
                .add_directory(dir_name, FileOptions::<'_, ()>::default())
                .map_err(|e| format!("{arc}: {e}"))?;
            continue;
        }
        let mut fopts: FileOptions<'_, ()> = FileOptions::default().compression_method(method);
        if opts.level > 0 {
            fopts = fopts.compression_level(Some(opts.level as i64));
        }
        if let Some(pw) = opts.password.as_deref().filter(|p| !p.is_empty()) {
            fopts = fopts.with_aes_encryption(zip::AesMode::Aes256, pw);
        }
        writer.start_file(arc.as_str(), fopts).map_err(|e| format!("{arc}: {e}"))?;
        let mut f = File::open(src).map_err(|e| e.to_string())?;
        copy_progress(&mut f, &mut writer, cancel, &mut done, total_in, arc, progress)?;
        count += 1;
    }
    if !opts.comment.is_empty() {
        let _ = writer.set_comment(opts.comment.as_str());
    }
    writer.finish().map_err(|e| format!("Cannot finish ZIP: {e}"))?;
    let out_len = std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
    Ok(CreateReport { entries: count, bytes_in: total_in, bytes_out: out_len })
}

fn create_7z(
    collected: &[(PathBuf, String, bool)],
    dest: &Path,
    opts: &CreateOptions,
    total_in: u64,
    cancel: &AtomicBool,
    progress: &mut (dyn FnMut(ProgressEvent) + Send),
) -> Result<CreateReport, String> {
    use sevenz_rust2::encoder_options::{EncoderOptions, LZMA2Options};
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderConfiguration, EncoderMethod, Password};
    let mut writer = ArchiveWriter::create(dest).map_err(|e| format!("Cannot create {}: {e}", dest.display()))?;
    let lzma_cfg: EncoderConfiguration = if opts.level == 0 {
        EncoderConfiguration::new(EncoderMethod::COPY)
    } else {
        let preset = opts.level.min(9) as u32;
        EncoderConfiguration::new(EncoderMethod::LZMA2)
            .with_options(EncoderOptions::LZMA2(LZMA2Options::with_preset(preset)))
    };
    if let Some(pw) = opts.password.as_deref().filter(|p| !p.is_empty()) {
        use sevenz_rust2::encoder_options::AesEncoderOptions;
        writer.set_content_methods(vec![
            EncoderConfiguration::from(AesEncoderOptions::new(Password::new(pw))),
            lzma_cfg,
        ]);
        writer.set_encrypt_header(true);
    } else {
        writer.set_content_methods(vec![lzma_cfg]);
    }
    let mut done = 0u64;
    let mut count = 0usize;
    for (src, arc, is_dir) in collected {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.to_string());
        }
        let entry = ArchiveEntry::from_path(src, arc.clone());
        if *is_dir {
            writer
                .push_archive_entry(entry, None::<&[u8]>)
                .map_err(|e| format!("{arc}: {e}"))?;
        } else {
            let f = File::open(src).map_err(|e| e.to_string())?;
            let size = std::fs::metadata(src).map(|m| m.len()).unwrap_or(0);
            writer
                .push_archive_entry(entry, Some(f))
                .map_err(|e| format!("{arc}: {e}"))?;
            done += size;
            progress(ProgressEvent { done, total: total_in, current: arc.clone() });
            count += 1;
        }
    }
    writer.finish().map_err(|e| format!("Cannot finish 7z: {e}"))?;
    let out_len = std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
    Ok(CreateReport { entries: count, bytes_in: total_in, bytes_out: out_len })
}

fn build_tar<W: Write>(
    enc: W,
    collected: &[(PathBuf, String, bool)],
    total_in: u64,
    cancel: &AtomicBool,
    progress: &mut (dyn FnMut(ProgressEvent) + Send),
) -> Result<W, String> {
    let mut builder = tar::Builder::new(enc);
    let mut done = 0u64;
    for (src, arc, is_dir) in collected {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.to_string());
        }
        if *is_dir {
            builder.append_dir(arc, src).map_err(|e| format!("{arc}: {e}"))?;
        } else {
            let mut f = File::open(src).map_err(|e| e.to_string())?;
            builder.append_file(arc, &mut f).map_err(|e| format!("{arc}: {e}"))?;
            done += std::fs::metadata(src).map(|m| m.len()).unwrap_or(0);
            progress(ProgressEvent { done, total: total_in, current: arc.clone() });
        }
    }
    builder.finish().map_err(|e| format!("Cannot finish TAR: {e}"))?;
    builder.into_inner().map_err(|e| e.to_string())
}

fn create_tar(
    collected: &[(PathBuf, String, bool)],
    dest: &Path,
    opts: &CreateOptions,
    total_in: u64,
    cancel: &AtomicBool,
    progress: &mut (dyn FnMut(ProgressEvent) + Send),
) -> Result<CreateReport, String> {
    let file = File::create(dest).map_err(|e| format!("Cannot create {}: {e}", dest.display()))?;
    let level = opts.level.min(9) as u32;
    let count = collected.iter().filter(|(_, _, d)| !d).count();
    match opts.format {
        CreateFormat::Tar => {
            let _ = build_tar(file, collected, total_in, cancel, progress)?;
        }
        CreateFormat::TarGz => {
            let enc = flate2::write::GzEncoder::new(file, flate2::Compression::new(level));
            let enc = build_tar(enc, collected, total_in, cancel, progress)?;
            enc.finish().map_err(|e| e.to_string())?;
        }
        CreateFormat::TarBz2 => {
            let enc = bzip2::write::BzEncoder::new(file, bzip2::Compression::new(level));
            let enc = build_tar(enc, collected, total_in, cancel, progress)?;
            enc.finish().map_err(|e| e.to_string())?;
        }
        CreateFormat::TarXz => {
            let enc = xz2::write::XzEncoder::new(file, level);
            let enc = build_tar(enc, collected, total_in, cancel, progress)?;
            enc.finish().map_err(|e| e.to_string())?;
        }
        CreateFormat::TarZst => {
            let lvl = if opts.level == 0 { 1 } else { opts.level as i32 };
            let enc = zstd::stream::write::Encoder::new(file, lvl)
                .map_err(|e| e.to_string())?
                .auto_finish();
            let _enc = build_tar(enc, collected, total_in, cancel, progress)?;
            // auto_finish flushes on drop
        }
        _ => unreachable!(),
    }
    let out_len = std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
    Ok(CreateReport { entries: count, bytes_in: total_in, bytes_out: out_len })
}

/// Append files to an existing ZIP (WinRAR "add to archive").
pub fn add_to_zip(
    archive_path: &Path,
    inputs: &[PathBuf],
    opts: &CreateOptions,
    cancel: &AtomicBool,
    progress: &mut (dyn FnMut(ProgressEvent) + Send),
) -> Result<CreateReport, String> {
    use zip::write::FileOptions;
    use zip::{CompressionMethod, ZipWriter};
    let existing: HashSet<String> = list_zip(archive_path)
        .map(|es| es.into_iter().map(|e| e.name).collect())
        .unwrap_or_default();
    let collected = collect_inputs(inputs)?;
    let total_in: u64 = collected
        .iter()
        .filter(|(_, _, d)| !d)
        .map(|(p, _, _)| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0))
        .sum();
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(archive_path)
        .map_err(|e| format!("Cannot open {}: {e}", archive_path.display()))?;
    let mut writer = ZipWriter::new_append(file).map_err(|e| format!("Cannot append to ZIP: {e}"))?;
    let method = if opts.level == 0 {
        CompressionMethod::Stored
    } else {
        CompressionMethod::Deflated
    };
    let mut done = 0u64;
    let mut count = 0usize;
    let mut skipped = 0usize;
    for (src, arc, is_dir) in &collected {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.to_string());
        }
        if *is_dir {
            continue;
        }
        if existing.contains(arc) {
            skipped += 1;
            done += std::fs::metadata(src).map(|m| m.len()).unwrap_or(0);
            continue;
        }
        let mut fopts: FileOptions<'_, ()> = FileOptions::default().compression_method(method);
        if opts.level > 0 {
            fopts = fopts.compression_level(Some(opts.level as i64));
        }
        if let Some(pw) = opts.password.as_deref().filter(|p| !p.is_empty()) {
            fopts = fopts.with_aes_encryption(zip::AesMode::Aes256, pw);
        }
        writer.start_file(arc.as_str(), fopts).map_err(|e| format!("{arc}: {e}"))?;
        let mut f = File::open(src).map_err(|e| e.to_string())?;
        copy_progress(&mut f, &mut writer, cancel, &mut done, total_in, arc, progress)?;
        count += 1;
    }
    writer.finish().map_err(|e| format!("Cannot finish ZIP: {e}"))?;
    let out_len = std::fs::metadata(archive_path).map(|m| m.len()).unwrap_or(0);
    let _ = skipped;
    Ok(CreateReport { entries: count, bytes_in: total_in, bytes_out: out_len })
}

/// Extract to a temp folder and re-pack in another format (PeaZip "convert").
pub fn convert_archive(
    src_archive: &Path,
    dest: &Path,
    src_password: Option<&str>,
    opts: &CreateOptions,
    cancel: &AtomicBool,
    progress: &mut (dyn FnMut(ProgressEvent) + Send),
) -> Result<CreateReport, String> {
    let tmp_root = temp_root().join(format!(
        "betterwinrar-convert-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp_root);
    std::fs::create_dir_all(&tmp_root).map_err(|e| e.to_string())?;
    let extract_opts = ExtractOptions {
        password: src_password.map(|s| s.to_string()),
        smart: false,
        overwrite: OverwritePolicy::Overwrite,
        selected: None,
    };
    let result = (|| -> Result<CreateReport, String> {
        extract_archive(src_archive, &tmp_root, &extract_opts, cancel, progress)?;
        let inputs: Vec<PathBuf> = std::fs::read_dir(&tmp_root)
            .map_err(|e| e.to_string())?
            .flatten()
            .map(|e| e.path())
            .collect();
        if inputs.is_empty() {
            return Err("Archive contains no files to convert".into());
        }
        create_archive(&inputs, dest, opts, cancel, progress)
    })();
    let _ = std::fs::remove_dir_all(&tmp_root);
    result
}

/// Set/replace the comment of an existing ZIP archive (WinRAR "Comment").
pub fn set_zip_comment(path: &Path, comment: &str) -> Result<(), String> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| format!("Cannot open {}: {e}", path.display()))?;
    let mut writer = zip::ZipWriter::new_append(file)
        .map_err(|e| format!("Cannot open ZIP archive: {e}"))?;
    writer.set_comment(comment);
    writer.finish().map_err(|e| format!("Cannot write ZIP comment: {e}"))?;
    Ok(())
}

/// Delete entries from an archive by rewriting it without them
/// (WinRAR "Delete"). Externally-managed formats (RAR etc.) cannot be
/// recreated, so they are refused with a convert-first message.
pub fn delete_entries(
    src: &Path,
    remove: &HashSet<String>,
    password: Option<String>,
    cancel: &AtomicBool,
    progress: &mut (dyn FnMut(ProgressEvent) + Send),
) -> Result<CreateReport, String> {
    if remove.is_empty() {
        return Err("No entries selected to delete".into());
    }
    let kind = detect_kind(src);
    let format = match kind {
        ArchiveKind::Zip => CreateFormat::Zip,
        ArchiveKind::SevenZ => CreateFormat::SevenZ,
        ArchiveKind::Tar => CreateFormat::Tar,
        ArchiveKind::TarGz => CreateFormat::TarGz,
        ArchiveKind::TarBz2 => CreateFormat::TarBz2,
        ArchiveKind::TarXz => CreateFormat::TarXz,
        ArchiveKind::TarZst => CreateFormat::TarZst,
        ArchiveKind::External => {
            return Err(
                "Entries cannot be deleted from RAR archives (RAR cannot be recreated). \
                 Convert to 7z first, then delete the entries."
                    .into(),
            )
        }
        _ => return Err(format!("Deleting entries is not supported for {}", kind.label())),
    };
    let entries = list_entries(src, password.as_deref())?;
    let keep: HashSet<String> = entries
        .iter()
        .filter(|e| !remove.contains(&e.name))
        .map(|e| e.name.clone())
        .collect();
    if !entries.iter().any(|e| remove.contains(&e.name)) {
        return Err("None of the selected entries were found in the archive".into());
    }
    let tmp_root = temp_root().join(format!("betterwinrar-delete-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_root);
    std::fs::create_dir_all(&tmp_root).map_err(|e| e.to_string())?;
    let mut tmp_dest_os = src.as_os_str().to_os_string();
    tmp_dest_os.push(".bwr-tmp");
    let tmp_dest = PathBuf::from(tmp_dest_os);

    let comment = if format == CreateFormat::Zip {
        zip_comment(src).unwrap_or_default()
    } else {
        String::new()
    };
    let attempt = (|| -> Result<CreateReport, String> {
        let opts = ExtractOptions {
            password: password.clone(),
            smart: false,
            overwrite: OverwritePolicy::Overwrite,
            selected: Some(keep),
        };
        extract_archive(src, &tmp_root, &opts, cancel, progress)?;
        let inputs: Vec<PathBuf> = std::fs::read_dir(&tmp_root)
            .map_err(|e| e.to_string())?
            .flatten()
            .map(|e| e.path())
            .collect();
        let copts = CreateOptions {
            format,
            level: 5,
            password: if matches!(format, CreateFormat::Zip | CreateFormat::SevenZ) {
                password.clone()
            } else {
                None
            },
            comment,
        };
        create_archive(&inputs, &tmp_dest, &copts, cancel, progress)
    })();

    match attempt {
        Ok(rep) => {
            let _ = std::fs::remove_dir_all(&tmp_root);
            std::fs::remove_file(src).map_err(|e| {
                let _ = std::fs::remove_file(&tmp_dest);
                format!("Cannot replace {}: {e}", src.display())
            })?;
            std::fs::rename(&tmp_dest, src)
                .map_err(|e| format!("Cannot replace {}: {e}", src.display()))?;
            Ok(rep)
        }
        Err(e) => {
            let _ = std::fs::remove_dir_all(&tmp_root);
            let _ = std::fs::remove_file(&tmp_dest);
            Err(e)
        }
    }
}

// ---------------------------------------------------------------------------
// Single-entry helpers (preview / open, hash), hashing, split & join
// ---------------------------------------------------------------------------

/// Extract one entry to a temp folder and return its path (for "Open").
/// Extract one entry into the shared preview cache (used by hover previews).
/// The cache lives in the OS temp dir and is deleted by
/// [`purge_preview_cache`] when the archive is closed.
pub fn extract_entry_to_cache(
    archive: &Path,
    entry_name: &str,
    password: Option<&str>,
) -> Result<PathBuf, String> {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let cache_dir = temp_root().join("betterwinrar-preview-cache");
    std::fs::create_dir_all(&cache_dir).map_err(|e| e.to_string())?;
    let mut hasher = DefaultHasher::new();
    archive.to_string_lossy().hash(&mut hasher);
    entry_name.hash(&mut hasher);
    if let Ok(meta) = std::fs::metadata(archive) {
        meta.len().hash(&mut hasher);
        if let Ok(mtime) = meta.modified() {
            if let Ok(d) = mtime.duration_since(UNIX_EPOCH) {
                d.as_secs().hash(&mut hasher);
            }
        }
    }
    let base: String = entry_name
        .rsplit('/')
        .next()
        .unwrap_or("preview")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .collect();
    let base = if base.is_empty() { "preview".to_string() } else { base };
    let cache_path = cache_dir.join(format!("{:016x}-{}", hasher.finish(), base));
    if cache_path.is_file() && std::fs::metadata(&cache_path).map(|m| m.len()).unwrap_or(0) > 0 {
        return Ok(cache_path);
    }
    let staging = temp_root().join(format!("betterwinrar-preview-stage-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
    let mut sel = HashSet::new();
    sel.insert(entry_name.to_string());
    let opts = ExtractOptions {
        password: password.map(|s| s.to_string()),
        smart: false,
        overwrite: OverwritePolicy::Overwrite,
        selected: Some(sel),
    };
    let cancel = AtomicBool::new(false);
    let mut progress = |_ev: ProgressEvent| {};
    let report = match extract_archive(archive, &staging, &opts, &cancel, &mut progress) {
        Ok(r) => r,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e);
        }
    };
    // Built-in extractors report per-entry failures (e.g. wrong
    // password) inside the report while still returning Ok, possibly
    // leaving a partial file behind. Never cache that as a good
    // preview - a later attempt with the right password must re-extract.
    if !report.failed.is_empty() {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(report.failed.join("\n"));
    }
    if report.extracted == 0 {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(format!("Entry not found in archive: {entry_name}"));
    }
    let staged = safe_join(&staging, entry_name)?;
    if !staged.is_file() {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(format!("Entry not found in archive: {entry_name}"));
    }
    if std::fs::rename(&staged, &cache_path).is_err() {
        std::fs::copy(&staged, &cache_path)
            .map_err(|e| format!("Cannot cache preview copy: {e}"))?;
    }
    let _ = std::fs::remove_dir_all(&staging);
    Ok(cache_path)
}

/// Delete all temporary preview extractions (hover previews + View previews).
pub fn purge_preview_cache() {
    let t = temp_root();
    let dirs = [
        t.join("betterwinrar-preview-cache"),
        t.join("betterwinrar-preview"),
        t.join("betterwinrar-dragout"),
        t.join(format!("betterwinrar-preview-stage-{}", std::process::id())),
    ];
    // Brief retry: a still-running ffmpeg child from a video preview may
    // hold cache files open for a moment after we ask it to stop.
    for _ in 0..6 {
        let mut remaining = false;
        for d in &dirs {
            let _ = std::fs::remove_dir_all(d);
            if d.exists() {
                remaining = true;
            }
        }
        if !remaining {
            break;
        }
        std::thread::sleep(Duration::from_millis(120));
    }
}

pub fn extract_entry_to_temp(
    archive: &Path,
    entry_name: &str,
    password: Option<&str>,
) -> Result<PathBuf, String> {
    let base = temp_root().join("betterwinrar-preview");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).map_err(|e| e.to_string())?;
    let mut sel = HashSet::new();
    sel.insert(entry_name.to_string());
    let opts = ExtractOptions {
        password: password.map(|s| s.to_string()),
        smart: false,
        overwrite: OverwritePolicy::Overwrite,
        selected: Some(sel),
    };
    let cancel = AtomicBool::new(false);
    let mut progress = |_ev: ProgressEvent| {};
    let report = extract_archive(archive, &base, &opts, &cancel, &mut progress)?;
    if !report.failed.is_empty() {
        return Err(report.failed.join("\n"));
    }
    let out = safe_join(&base, entry_name)?;
    if out.is_file() {
        Ok(out)
    } else {
        Err(format!("Entry not found in archive: {entry_name}"))
    }
}

#[derive(Debug, Clone)]
pub struct FileHashes {
    pub sha256: String,
    pub md5: String,
    pub size: u64,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn hash_file(path: &Path) -> Result<FileHashes, String> {
    use sha2::Digest;
    let mut f = File::open(path).map_err(|e| format!("Cannot open {}: {e}", path.display()))?;
    let mut sha = sha2::Sha256::new();
    let mut md5h = md5::Context::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        sha.update(&buf[..n]);
        md5h.consume(&buf[..n]);
        size += n as u64;
    }
    Ok(FileHashes {
        sha256: hex(&sha.finalize()),
        md5: hex(&md5h.compute().as_ref()),
        size,
    })
}

// ---------------------------------------------------------------------------
// Generic split / join (WinRAR volumes, PeaZip split)
// ---------------------------------------------------------------------------

pub fn split_file(
    path: &Path,
    part_size: u64,
    cancel: &AtomicBool,
    progress: &mut (dyn FnMut(ProgressEvent) + Send),
) -> Result<Vec<PathBuf>, String> {
    if part_size == 0 {
        return Err("Part size must be greater than zero".into());
    }
    let total = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    let mut src = File::open(path).map_err(|e| e.to_string())?;
    let mut parts = Vec::new();
    let mut idx = 1u64;
    let mut done = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            for p in &parts {
                let _ = std::fs::remove_file(p);
            }
            return Err(CANCELLED.to_string());
        }
        let mut part_path = path.as_os_str().to_os_string();
        part_path.push(format!(".{idx:03}"));
        let part_path = PathBuf::from(part_path);
        let mut part = File::create(&part_path).map_err(|e| e.to_string())?;
        let written = io::copy(&mut (&mut src).take(part_size), &mut part).map_err(|e| e.to_string())?;
        part.flush().map_err(|e| e.to_string())?;
        done += written;
        parts.push(part_path);
        progress(ProgressEvent { done, total, current: format!("part {idx}") });
        idx += 1;
        if written < part_size {
            break;
        }
    }
    Ok(parts)
}

pub fn join_parts(
    first_part: &Path,
    dest: &Path,
    cancel: &AtomicBool,
    progress: &mut (dyn FnMut(ProgressEvent) + Send),
) -> Result<u64, String> {
    // collect parts: replace trailing .NNN with .001, .002, ...
    let os = first_part.as_os_str().to_string_lossy().to_string();
    let Some(dot) = os.rfind('.') else {
        return Err("Expected a split part like file.zip.001".into());
    };
    let stem = &os[..dot];
    let mut ordered: Vec<PathBuf> = Vec::new();
    let mut idx = 1u64;
    loop {
        let cand = PathBuf::from(format!("{stem}.{idx:03}"));
        if cand.is_file() {
            ordered.push(cand);
            idx += 1;
        } else {
            if ordered.is_empty() {
                return Err(format!("First part not found: {}", cand.display()));
            }
            // is there a later part? then this middle one is missing -> name it
            let later_exists = (idx + 1..idx + 50).any(|i| Path::new(&format!("{stem}.{i:03}")).is_file());
            if later_exists {
                return Err(format!(
                    "Missing volume: {}.{:03} — please add the missing part and retry",
                    stem, idx
                ));
            }
            break;
        }
    }
    let total: u64 = ordered.iter().map(|p| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)).sum();
    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    let mut out = File::create(dest).map_err(|e| format!("Cannot create {}: {e}", dest.display()))?;
    let mut done = 0u64;
    for part in &ordered {
        if cancel.load(Ordering::Relaxed) {
            let _ = std::fs::remove_file(dest);
            return Err(CANCELLED.to_string());
        }
        let mut f = File::open(part).map_err(|e| e.to_string())?;
        let name = part.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        copy_progress(&mut f, &mut out, cancel, &mut done, total, &name, progress)?;
    }
    out.flush().map_err(|e| e.to_string())?;
    Ok(done)
}

/// Suggested output path when joining `foo.zip.001` -> `foo.zip`.
pub fn joined_name(first_part: &Path) -> PathBuf {
    let os = first_part.as_os_str().to_string_lossy().to_string();
    if let Some(dot) = os.rfind('.') {
        let tail = &os[dot + 1..];
        if tail.len() == 3 && tail.chars().all(|c| c.is_ascii_digit()) {
            return PathBuf::from(&os[..dot]);
        }
    }
    first_part.with_extension("joined")
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool as AB;

    fn sleep_progress(_: ProgressEvent) {}

    #[test]
    fn zip_roundtrip() {
        let dir = std::env::temp_dir().join(format!("bwr-test-zip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src/sub")).unwrap();
        std::fs::write(dir.join("src/hello.txt"), b"hello betterwinrar").unwrap();
        std::fs::write(dir.join("src/sub/data.bin"), vec![7u8; 5000]).unwrap();

        let dest = dir.join("out.zip");
        let cancel = AB::new(false);
        let mut p = sleep_progress;
        let rep = create_archive(
            &[dir.join("src")],
            &dest,
            &CreateOptions { format: CreateFormat::Zip, level: 5, password: Some("test123".into()), comment: "hi".into() },
            &cancel,
            &mut p,
        )
        .unwrap();
        assert_eq!(rep.entries, 2);
        assert_eq!(zip_comment(&dest).as_deref(), Some("hi"));

        let entries = list_entries(&dest, None).unwrap();
        assert!(entries.iter().any(|e| e.name == "src/hello.txt"));
        assert!(entries.iter().filter(|e| !e.is_dir).all(|e| e.encrypted));

        let outdir = dir.join("extracted");
        let opts = ExtractOptions {
            password: Some("test123".into()),
            smart: true,
            overwrite: OverwritePolicy::Overwrite,
            selected: None,
        };
        let rep = extract_archive(&dest, &outdir, &opts, &cancel, &mut p).unwrap();
        assert_eq!(rep.failed.len(), 0, "{:?}", rep.failed);
        // smart extract strips src/
        assert_eq!(std::fs::read(outdir.join("hello.txt")).unwrap(), b"hello betterwinrar");

        let test = test_archive(&dest, Some("test123"), &cancel, &mut p).unwrap();
        assert_eq!(test.checked, 2);
        assert!(test.bad.is_empty());

        let bad = test_archive(&dest, Some("wrong"), &cancel, &mut p).unwrap();
        assert!(!bad.bad.is_empty());

        // comment editing + entry deletion (WinRAR toolbar Comment/Delete)
        set_zip_comment(&dest, "changed comment").unwrap();
        assert_eq!(zip_comment(&dest).as_deref(), Some("changed comment"));
        let mut remove = HashSet::new();
        remove.insert("src/sub/data.bin".to_string());
        let cancel2 = AB::new(false);
        delete_entries(&dest, &remove, Some("test123".into()), &cancel2, &mut p).unwrap();
        let after = list_entries(&dest, Some("test123")).unwrap();
        assert!(!after.iter().any(|e| e.name == "src/sub/data.bin"), "{after:?}");
        assert!(after.iter().any(|e| e.name == "src/hello.txt"), "{after:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sevenz_and_targz_roundtrip() {
        let dir = std::env::temp_dir().join(format!("bwr-test-7z-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/a.txt"), b"seven zed seven zed seven zed").unwrap();

        let cancel = AB::new(false);
        let mut p = sleep_progress;

        let d7 = dir.join("out.7z");
        create_archive(
            &[dir.join("src")],
            &d7,
            &CreateOptions { format: CreateFormat::SevenZ, level: 5, password: None, comment: String::new() },
            &cancel,
            &mut p,
        )
        .unwrap();
        let entries = list_entries(&d7, None).unwrap();
        assert!(entries.iter().any(|e| e.name == "src/a.txt"), "{entries:?}");
        let out7 = dir.join("out7");
        let rep = extract_archive(&d7, &out7, &ExtractOptions::default(), &cancel, &mut p).unwrap();
        assert!(rep.failed.is_empty(), "{:?}", rep.failed);
        assert_eq!(std::fs::read(out7.join("src/a.txt")).unwrap(), b"seven zed seven zed seven zed");

        let dt = dir.join("out.tar.gz");
        create_archive(
            &[dir.join("src")],
            &dt,
            &CreateOptions { format: CreateFormat::TarGz, level: 6, password: None, comment: String::new() },
            &cancel,
            &mut p,
        )
        .unwrap();
        let entries = list_entries(&dt, None).unwrap();
        assert!(entries.iter().any(|e| e.name == "src/a.txt"));
        let outt = dir.join("outt");
        let rep = extract_archive(&dt, &outt, &ExtractOptions::default(), &cancel, &mut p).unwrap();
        assert!(rep.failed.is_empty(), "{:?}", rep.failed);
        assert_eq!(std::fs::read(outt.join("src/a.txt")).unwrap(), b"seven zed seven zed seven zed");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn split_join_roundtrip_and_missing_volume() {
        let dir = std::env::temp_dir().join(format!("bwr-test-split-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("blob.zip");
        std::fs::write(&src, vec![42u8; 2500]).unwrap();
        let cancel = AB::new(false);
        let mut p = sleep_progress;
        let parts = split_file(&src, 1000, &cancel, &mut p).unwrap();
        assert_eq!(parts.len(), 3);
        let joined = dir.join("joined.zip");
        let n = join_parts(&parts[0], &joined, &cancel, &mut p).unwrap();
        assert_eq!(n, 2500);
        assert_eq!(std::fs::read(&joined).unwrap(), vec![42u8; 2500]);

        std::fs::remove_file(&parts[1]).unwrap();
        let err = join_parts(&parts[0], &dir.join("back.zip"), &cancel, &mut p).unwrap_err();
        assert!(err.contains("blob.zip.002"), "missing volume must be named, got: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn safe_join_rejects_escape() {
        assert!(safe_join(Path::new("/tmp/out"), "../evil.txt").is_err());
        assert!(safe_join(Path::new("/tmp/out"), "a/b.txt").is_ok());
    }
}
