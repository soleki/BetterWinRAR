//! egui UI for BetterWinRAR.
//!
//! Why egui (and not Tauri)? For an archive manager the hot path is huge
//! file tables and background extraction jobs. egui gives us a single
//! portable .exe with no WebView2 runtime to install, no JS/Rust IPC
//! serialisation per row, and instant startup — while still looking like a
//! modern Win11-era tool. See README for the full comparison.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use egui::{Color32, RichText};
use egui_extras::{Column, TableBuilder};
use serde::{Deserialize, Serialize};

use crate::archive::*;

// ---------------------------------------------------------------------------
// Settings (portable: JSON next to the exe, like PeaZip's portable mode)
// ---------------------------------------------------------------------------

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    pub theme: String,
    pub smart_extract: bool,
    pub open_after_extract: bool,
    pub overwrite_policy: String, // Ask | Overwrite | Skip
    pub recent: Vec<String>,
    #[serde(default)]
    pub favorites: Vec<String>,
    /// Custom folder for temporary extraction/preview files (empty = system temp)
    #[serde(default)]
    pub temp_dir: String,
    /// Expand archive folders automatically when an archive is opened
    #[serde(default = "default_true")]
    pub auto_expand_folders: bool,
    /// Hover previews per media kind
    #[serde(default = "default_true")]
    pub preview_image: bool,
    #[serde(default = "default_true")]
    pub preview_video: bool,
    #[serde(default = "default_true")]
    pub preview_audio: bool,
    /// User permanently declined the first-run 7-Zip engine offer
    #[serde(default)]
    pub engine_prompt_dismissed: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: "Midnight".into(),
            smart_extract: true,
            open_after_extract: true,
            overwrite_policy: "Ask".into(),
            recent: Vec::new(),
            favorites: Vec::new(),
            temp_dir: String::new(),
            auto_expand_folders: true,
            preview_image: true,
            preview_video: true,
            preview_audio: true,
            engine_prompt_dismissed: false,
        }
    }
}

fn settings_path() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            return dir.join("betterwinrar-settings.json");
        }
    }
    PathBuf::from("betterwinrar-settings.json")
}

fn load_settings() -> Settings {
    let p = settings_path();
    if let Ok(text) = std::fs::read_to_string(&p) {
        if let Ok(s) = serde_json::from_str::<Settings>(&text) {
            return s;
        }
    }
    Settings::default()
}

// ---------------------------------------------------------------------------
// Background jobs
// ---------------------------------------------------------------------------

enum JobEvent {
    Progress(ProgressEvent),
    ArchiveOpened {
        path: PathBuf,
        entries: Vec<EntryInfo>,
        password: Option<String>,
    },
    Done {
        summary: String,
        open_archive: Option<PathBuf>,
        open_password: Option<String>,
        refresh_current: bool,
    },
    HashDone {
        path: PathBuf,
        hashes: FileHashes,
    },
    OpenedFile(PathBuf),
    Failed {
        message: String,
    },
    NeedPassword {
        path: PathBuf,
        message: String,
    },
}

struct Job {
    label: String,
    tab_id: u64,
    rx: mpsc::Receiver<JobEvent>,
    cancel: Arc<AtomicBool>,
    started: Instant,
    progress: ProgressEvent,
    sample_done: u64,
    sample_time: Instant,
    speed_bps: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OverwriteChoice {
    Ask,
    Overwrite,
    Skip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortCol {
    Name,
    Size,
    Packed,
    Ratio,
    Modified,
    Method,
    Crc,
}

enum PendingPasswordAction {
    OpenArchive(PathBuf),
    Extract {
        dest: PathBuf,
        smart: bool,
        open_after: bool,
        selected: Option<HashSet<String>>,
        force_space: bool,
    },
    Test,
    OpenEntry(String),
    Preview(String),
}

struct PendingExtract {
    dest: PathBuf,
    smart: bool,
    open_after: bool,
    selected: Option<HashSet<String>>,
    conflicts: usize,
}

enum TableAction {
    ToggleDir(String),
    OpenEntry(usize),
    ExtractSelected {
        names: HashSet<String>,
        dest: PathBuf,
    },
    DeleteSelected(HashSet<String>),
    CopyName(String),
}

/// Per-tab archive state. The app's own archive fields always hold the
/// *active* tab's state; switching tabs snapshots them into the tab slot
/// and loads the target tab's snapshot (browser-tab model).
#[derive(Clone)]
struct ArchiveTabState {
    id: u64,
    archive_path: Option<PathBuf>,
    entries: Vec<EntryInfo>,
    filtered: Vec<usize>,
    selected: HashSet<usize>,
    selection_anchor: Option<usize>,
    filter: String,
    applied_filter: String,
    sort_col: SortCol,
    sort_asc: bool,
    applied_sort: (SortCol, bool),
    volume: Option<VolumeInfo>,
    comment: Option<String>,
    current_password: Option<String>,
    archive_password_input: String,
    address_text: String,
    tree_rows: Vec<TreeRow>,
    collapsed_paths: HashSet<String>,
    all_dir_paths: Vec<String>,
}

impl ArchiveTabState {
    fn empty(id: u64) -> Self {
        Self {
            id,
            archive_path: None,
            entries: Vec::new(),
            filtered: Vec::new(),
            selected: HashSet::new(),
            selection_anchor: None,
            filter: String::new(),
            applied_filter: String::new(),
            sort_col: SortCol::Name,
            sort_asc: true,
            applied_sort: (SortCol::Name, true),
            volume: None,
            comment: None,
            current_password: None,
            archive_password_input: String::new(),
            address_text: String::new(),
            tree_rows: Vec::new(),
            collapsed_paths: HashSet::new(),
            all_dir_paths: Vec::new(),
        }
    }
}

pub struct BetterWinRarApp {
    // archive state
    archive_path: Option<PathBuf>,
    entries: Vec<EntryInfo>,
    filtered: Vec<usize>,
    selected: HashSet<usize>,
    selection_anchor: Option<usize>,
    filter: String,
    applied_filter: String,
    sort_col: SortCol,
    sort_asc: bool,
    applied_sort: (SortCol, bool),
    volume: Option<VolumeInfo>,
    comment: Option<String>,
    current_password: Option<String>,
    archive_password_input: String,
    engine: Option<PathBuf>,
    show_engine_prompt: bool,
    engine_download_rx: Option<mpsc::Receiver<Result<PathBuf, String>>>,
    engine_installer_launched_at: Option<Instant>,
    engine_prompt_error: Option<String>,
    tabs: Vec<ArchiveTabState>,
    active_tab: usize,
    next_tab_id: u64,
    address_text: String,
    find_focus_pending: bool,
    show_info: bool,
    show_delete: bool,
    delete_preview: Vec<String>,
    show_comment: bool,
    comment_text: String,
    // hover image preview (temp-extracted, purged on archive close)
    preview_hover_entry: Option<usize>,
    hover_since: Instant,
    preview_entry: Option<String>,
    preview_failed_keys: std::collections::HashSet<String>,
    preview_pw_dismissed_key: Option<String>,
    preview_attempt_used_empty: bool,
    preview_state: PreviewState,
    preview_rx: Option<mpsc::Receiver<PreviewEvent>>,
    preview_frames: Vec<egui::TextureHandle>,
    preview_delays: Vec<Duration>,
    preview_dims: Vec<[u32; 2]>,
    preview_frame_idx: usize,
    preview_frame_at: Instant,
    preview_title: String,
    preview_info: String,
    preview_mem_cache: std::collections::HashMap<String, Arc<PreviewData>>,
    preview_kind: PreviewKind,
    preview_file_path: Option<PathBuf>,
    preview_duration: Option<f64>,
    audio_cmd_tx: Option<mpsc::Sender<AudioCmd>>,
    audio_state_rx: Option<mpsc::Receiver<AudioState>>,
    audio_playing: bool,
    audio_starting: bool,
    audio_has_sink: bool,
    audio_pos_cached: Option<f64>,
    preview_source_idx: Option<usize>,
    preview_last_seen: Instant,
    preview_overlay_rect: Option<egui::Rect>,
    preview_pos: Option<egui::Pos2>,
    video_frame_rx: Option<mpsc::Receiver<VideoMsg>>,
    video_texture: Option<egui::TextureHandle>,
    video_dims: [u32; 2],
    video_paused: bool,
    video_frames_shown: u32,
    video_next_at: Instant,
    video_muted: bool,
    video_fullscreen: bool,
    video_os_fullscreen: bool,
    video_pinned: bool,
    preview_closed_for: Option<String>,
    preview_reanchor: bool,
    preview_keep_until: Option<Instant>,
    drag_select_start: Option<egui::Pos2>,
    drag_select_current: Option<egui::Pos2>,
    drag_out_press_pos: Option<egui::Pos2>,
    drag_out_press_entry: Option<usize>,
    drag_out_started: bool,
    drag_out_ready: bool,
    drag_out_pending_drop: bool,
    drag_out_ole_started: bool,
    drag_out_paths: Vec<PathBuf>,
    drag_out_rx: Option<mpsc::Receiver<Result<Vec<PathBuf>, String>>>,
    drag_out_last_ptr: Option<egui::Pos2>,
    drag_hwnd: usize,
    app_icon: Option<egui::TextureHandle>,
    tree_rows: Vec<TreeRow>,
    collapsed_paths: HashSet<String>,
    all_dir_paths: Vec<String>,
    temp_dir_applied: String,

    // job / status
    job: Option<Job>,
    update_state: UpdateState,
    update_release: Option<UpdateRelease>,
    update_rx: Option<mpsc::Receiver<UpdateMsg>>,
    update_manual: bool,
    status: String,

    // dialogs
    show_create: bool,
    create_add_mode: bool,
    create_inputs: Vec<PathBuf>,
    create_dest: String,
    create_format: CreateFormat,
    create_level: u8,
    create_password: String,
    create_password2: String,
    create_comment: String,
    create_split_idx: usize,
    show_extract_to: bool,
    pending_extract_dialog: bool,
    extract_dest: String,
    extract_smart: bool,
    extract_open_after: bool,
    overwrite_choice: OverwriteChoice,
    pending_extract: Option<PendingExtract>,
    show_overwrite: bool,
    show_password_prompt: bool,
    password_input: String,
    pending_pw_action: Option<PendingPasswordAction>,
    show_convert: bool,
    convert_format: CreateFormat,
    convert_dest: String,
    convert_password: String,
    show_split: bool,
    split_source: String,
    split_part_mb: u64,
    show_join: bool,
    join_first: String,
    join_dest: String,
    show_hash: bool,
    hash_path: String,
    hash_display: String,
    show_settings: bool,
    show_about: bool,
    explorer_installed_exe: Option<String>,
    explorer_checked_at: Option<Instant>,

    settings: Settings,
    theme_dirty: bool,
}

const LEVEL_PRESETS: [(&str, u8); 4] = [
    ("Store (no compression)", 0),
    ("Fast", 1),
    ("Normal", 5),
    ("Maximum", 9),
];

const SPLIT_PRESETS: [(&str, u64); 6] = [
    ("Don't split", 0),
    ("10 MB parts", 10),
    ("100 MB parts", 100),
    ("700 MB parts (CD)", 700),
    ("1.44 GB parts (floppy)", 1470),
    ("4.7 GB parts (DVD)", 4810),
];

const ARCHIVE_FILTER_EXTS: &[&str] = &[
    "zip", "zipx", "7z", "rar", "tar", "tgz", "gz", "bz2", "xz", "zst", "iso", "cab", "wim",
    "arj", "lzh", "deb", "rpm", "jar", "apk",
];

impl BetterWinRarApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        initial: Option<PathBuf>,
        extract_dialog: bool,
    ) -> Self {
        let settings = load_settings();
        if !settings.temp_dir.trim().is_empty() {
            set_temp_root(PathBuf::from(settings.temp_dir.trim()));
        }
        // clean preview leftovers from any previous session (e.g. an
        // ffmpeg child that was still holding cache files at exit)
        purge_preview_cache();
        apply_theme(&cc.egui_ctx, &settings.theme);
        let overwrite_choice = match settings.overwrite_policy.as_str() {
            "Overwrite" => OverwriteChoice::Overwrite,
            "Skip" => OverwriteChoice::Skip,
            _ => OverwriteChoice::Ask,
        };
        let app_icon = {
            use std::io::Cursor as IoCursor;
            image::ImageReader::new(IoCursor::new(
                include_bytes!("../assets/betterwinrar.ico").as_slice(),
            ))
            .with_guessed_format()
            .ok()
            .and_then(|r| r.decode().ok())
            .map(|img| {
                let img = img.thumbnail(64, 64);
                let size = [img.width() as usize, img.height() as usize];
                let rgba = img.to_rgba8();
                cc.egui_ctx.load_texture(
                    "app-icon",
                    egui::ColorImage::from_rgba_unmultiplied(size, &rgba),
                    egui::TextureOptions::default(),
                )
            })
        };
        let mut app = Self {
            archive_path: None,
            entries: Vec::new(),
            filtered: Vec::new(),
            selected: HashSet::new(),
            selection_anchor: None,
            filter: String::new(),
            applied_filter: String::new(),
            sort_col: SortCol::Name,
            sort_asc: true,
            applied_sort: (SortCol::Name, true),
            volume: None,
            comment: None,
            current_password: None,
            archive_password_input: String::new(),
            engine: find_external_engine(),
            show_engine_prompt: false,
            engine_download_rx: None,
            engine_installer_launched_at: None,
            engine_prompt_error: None,
            tabs: vec![ArchiveTabState::empty(0)],
            active_tab: 0,
            next_tab_id: 1,
            address_text: String::new(),
            find_focus_pending: false,
            show_info: false,
            show_delete: false,
            delete_preview: Vec::new(),
            show_comment: false,
            comment_text: String::new(),
            preview_hover_entry: None,
            hover_since: Instant::now(),
            preview_entry: None,
            preview_failed_keys: std::collections::HashSet::new(),
            preview_pw_dismissed_key: None,
            preview_attempt_used_empty: true,
            preview_state: PreviewState::Idle,
            preview_rx: None,
            preview_frames: Vec::new(),
            preview_delays: Vec::new(),
            preview_dims: Vec::new(),
            preview_frame_idx: 0,
            preview_frame_at: Instant::now(),
            preview_title: String::new(),
            preview_info: String::new(),
            preview_mem_cache: std::collections::HashMap::new(),
            preview_kind: PreviewKind::Image,
            preview_file_path: None,
            preview_duration: None,
            audio_cmd_tx: None,
            audio_state_rx: None,
            audio_playing: false,
            audio_starting: false,
            audio_has_sink: false,
            audio_pos_cached: None,
            preview_source_idx: None,
            preview_last_seen: Instant::now(),
            preview_overlay_rect: None,
            preview_pos: None,
            video_frame_rx: None,
            video_texture: None,
            video_dims: [640, 360],
            video_paused: false,
            video_frames_shown: 0,
            video_next_at: Instant::now(),
            video_muted: false,
            video_fullscreen: false,
            video_os_fullscreen: false,
            video_pinned: false,
            preview_closed_for: None,
            preview_reanchor: false,
            preview_keep_until: None,
            drag_select_start: None,
            drag_select_current: None,
            drag_out_press_pos: None,
            drag_out_press_entry: None,
            drag_out_started: false,
            drag_out_ready: false,
            drag_out_pending_drop: false,
            drag_out_ole_started: false,
            drag_out_paths: Vec::new(),
            drag_out_rx: None,
            drag_out_last_ptr: None,
            drag_hwnd: 0,
            app_icon,
            tree_rows: Vec::new(),
            collapsed_paths: HashSet::new(),
            all_dir_paths: Vec::new(),
            temp_dir_applied: settings.temp_dir.clone(),
            job: None,
            update_state: UpdateState::Idle,
            update_release: None,
            update_rx: None,
            update_manual: false,
            status: "Drop an archive onto the window, or click Open.".into(),
            show_create: false,
            create_add_mode: false,
            create_inputs: Vec::new(),
            create_dest: String::new(),
            create_format: CreateFormat::Zip,
            create_level: 5,
            create_password: String::new(),
            create_password2: String::new(),
            create_comment: String::new(),
            create_split_idx: 0,
            show_extract_to: false,
            pending_extract_dialog: false,
            extract_dest: String::new(),
            extract_smart: settings.smart_extract,
            extract_open_after: settings.open_after_extract,
            overwrite_choice,
            pending_extract: None,
            show_overwrite: false,
            show_password_prompt: false,
            password_input: String::new(),
            pending_pw_action: None,
            show_convert: false,
            convert_format: CreateFormat::SevenZ,
            convert_dest: String::new(),
            convert_password: String::new(),
            show_split: false,
            split_source: String::new(),
            split_part_mb: 100,
            show_join: false,
            join_first: String::new(),
            join_dest: String::new(),
            show_hash: false,
            hash_path: String::new(),
            hash_display: String::new(),
            show_settings: false,
            show_about: false,
            explorer_installed_exe: None,
            explorer_checked_at: None,
            settings,
            theme_dirty: false,
        };
        match initial {
            Some(p) if p.is_file() && is_archive_path(&p) => {
                app.pending_extract_dialog = extract_dialog;
                app.open_archive_job(p, None);
            }
            Some(p) if p.exists() => app.open_create_dialog(vec![p], false),
            _ => {}
        }
        if app.engine.is_none() && !app.settings.engine_prompt_dismissed {
            app.show_engine_prompt = true;
        }
        app.check_for_updates(false);
        app
    }

    fn save_settings(&self) {
        if let Ok(text) = serde_json::to_string_pretty(&self.settings) {
            let _ = std::fs::write(settings_path(), text);
        }
    }

    fn sync_settings_from_ui(&mut self) {
        self.settings.smart_extract = self.extract_smart;
        self.settings.open_after_extract = self.extract_open_after;
        self.settings.overwrite_policy = match self.overwrite_choice {
            OverwriteChoice::Ask => "Ask".into(),
            OverwriteChoice::Overwrite => "Overwrite".into(),
            OverwriteChoice::Skip => "Skip".into(),
        };
        self.save_settings();
    }

    // -- filtering / sorting -------------------------------------------------

    fn recompute_filtered(&mut self) {
        let needle = self.filter.to_lowercase();
        let mut idx: Vec<usize> = (0..self.entries.len())
            .filter(|&i| needle.is_empty() || self.entries[i].name.to_lowercase().contains(&needle))
            .collect();
        let col = self.sort_col;
        idx.sort_by(|&a, &b| {
            let (ea, eb) = (&self.entries[a], &self.entries[b]);
            let ord = match col {
                SortCol::Name => ea.name.to_lowercase().cmp(&eb.name.to_lowercase()),
                SortCol::Size => ea.size.cmp(&eb.size).then_with(|| ea.name.cmp(&eb.name)),
                SortCol::Packed => ea.packed.cmp(&eb.packed).then_with(|| ea.name.cmp(&eb.name)),
                SortCol::Ratio => {
                    let ra = if ea.size > 0 { ea.packed as f64 / ea.size as f64 } else { 0.0 };
                    let rb = if eb.size > 0 { eb.packed as f64 / eb.size as f64 } else { 0.0 };
                    ra.partial_cmp(&rb)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then_with(|| ea.name.cmp(&eb.name))
                }
                SortCol::Method => ea.method.cmp(&eb.method).then_with(|| ea.name.cmp(&eb.name)),
                SortCol::Modified => ea.modified.cmp(&eb.modified).then_with(|| ea.name.cmp(&eb.name)),
                SortCol::Crc => ea.crc.cmp(&eb.crc).then_with(|| ea.name.cmp(&eb.name)),
            };
            // directories first within name sort
            if col == SortCol::Name && ea.is_dir != eb.is_dir {
                return if ea.is_dir { std::cmp::Ordering::Less } else { std::cmp::Ordering::Greater };
            }
            ord
        });
        if !self.sort_asc {
            idx.reverse();
        }
        self.filtered = idx;
        if self.filter.is_empty() {
            self.build_tree_rows();
        } else {
            self.tree_rows = self
                .filtered
                .iter()
                .map(|&i| {
                    let e = &self.entries[i];
                    TreeRow {
                        entry_idx: Some(i),
                        path: if e.is_dir { e.name.clone() } else { String::new() },
                        depth: 0,
                        is_dir: e.is_dir,
                        has_children: false,
                        collapsed: false,
                        agg_size: e.size,
                        agg_packed: e.packed,
                    }
                })
                .collect();
            self.all_dir_paths.clear();
        }
        self.applied_filter = self.filter.clone();
        self.applied_sort = (self.sort_col, self.sort_asc);
    }

    fn visible_count(&self) -> usize {
        if self.filter.is_empty() {
            self.tree_rows.len()
        } else {
            self.filtered.len()
        }
    }

    fn expand_all(&mut self) {
        self.collapsed_paths.clear();
        self.build_tree_rows();
    }

    fn collapse_all(&mut self) {
        self.collapsed_paths = self.all_dir_paths.iter().cloned().collect();
        self.build_tree_rows();
    }

    /// Build the hierarchical (tree) row list from the flat entry list:
    /// implicit folders are synthesized from paths, folder sizes are
    /// aggregated, siblings follow the current sort column.
    fn build_tree_rows(&mut self) {
        fn ensure_dir_path(
            path: &str,
            nodes: &mut Vec<TreeNode>,
            index: &mut std::collections::HashMap<String, usize>,
            roots: &mut Vec<usize>,
        ) -> usize {
            if let Some(&i) = index.get(path) {
                return i;
            }
            let (parent_path, component) = match path.rsplit_once('/') {
                Some((p, c)) => (p.to_string(), c.to_string()),
                None => (String::new(), path.to_string()),
            };
            let parent_idx = if parent_path.is_empty() {
                let _ = &parent_path;
                None
            } else {
                Some(ensure_dir_path(&parent_path, nodes, index, roots))
            };
            let idx = nodes.len();
            nodes.push(TreeNode {
                component,
                path: path.to_string(),
                is_dir: true,
                entry_idx: None,
                children: Vec::new(),
                agg_size: 0,
                agg_packed: 0,
            });
            index.insert(path.to_string(), idx);
            match parent_idx {
                Some(p) => nodes[p].children.push(idx),
                None => roots.push(idx),
            }
            idx
        }

        fn compute_agg(idx: usize, nodes: &mut Vec<TreeNode>) -> (u64, u64) {
            let mut s = nodes[idx].agg_size;
            let mut p = nodes[idx].agg_packed;
            let children = nodes[idx].children.clone();
            for c in children {
                let (cs, cp) = compute_agg(c, nodes);
                s += cs;
                p += cp;
            }
            nodes[idx].agg_size = s;
            nodes[idx].agg_packed = p;
            (s, p)
        }

        fn cmp_nodes(a: usize, b: usize, nodes: &[TreeNode], entries: &[EntryInfo], col: SortCol) -> std::cmp::Ordering {
            let (na, nb) = (&nodes[a], &nodes[b]);
            if na.is_dir != nb.is_dir {
                return if na.is_dir { std::cmp::Ordering::Less } else { std::cmp::Ordering::Greater };
            }
            let entry_of = |n: &TreeNode| n.entry_idx.and_then(|i| entries.get(i));
            let ord = match col {
                SortCol::Name => na.component.to_lowercase().cmp(&nb.component.to_lowercase()),
                SortCol::Size => na.agg_size.cmp(&nb.agg_size),
                SortCol::Packed => na.agg_packed.cmp(&nb.agg_packed),
                SortCol::Ratio => {
                    let ra = if na.agg_size > 0 { na.agg_packed as f64 / na.agg_size as f64 } else { 0.0 };
                    let rb = if nb.agg_size > 0 { nb.agg_packed as f64 / nb.agg_size as f64 } else { 0.0 };
                    ra.partial_cmp(&rb).unwrap_or(std::cmp::Ordering::Equal)
                }
                SortCol::Modified => {
                    let ma = entry_of(na).and_then(|e| e.modified).unwrap_or(0);
                    let mb = entry_of(nb).and_then(|e| e.modified).unwrap_or(0);
                    ma.cmp(&mb)
                }
                SortCol::Method => {
                    let ma = entry_of(na).map(|e| e.method.as_str()).unwrap_or("");
                    let mb = entry_of(nb).map(|e| e.method.as_str()).unwrap_or("");
                    ma.cmp(mb)
                }
                SortCol::Crc => {
                    let ca = entry_of(na).and_then(|e| e.crc).unwrap_or(0);
                    let cb = entry_of(nb).and_then(|e| e.crc).unwrap_or(0);
                    ca.cmp(&cb)
                }
            };
            ord.then_with(|| na.component.to_lowercase().cmp(&nb.component.to_lowercase()))
        }

        fn sort_children(idx: usize, nodes: &mut Vec<TreeNode>, entries: &[EntryInfo], col: SortCol, asc: bool) {
            let mut children = std::mem::take(&mut nodes[idx].children);
            children.sort_by(|&a, &b| cmp_nodes(a, b, nodes, entries, col));
            if !asc {
                children.reverse();
            }
            nodes[idx].children = children;
            let children = nodes[idx].children.clone();
            for c in children {
                sort_children(c, nodes, entries, col, asc);
            }
        }

        fn walk(
            idx: usize,
            depth: usize,
            nodes: &[TreeNode],
            collapsed: &HashSet<String>,
            rows: &mut Vec<TreeRow>,
            all_dirs: &mut Vec<String>,
        ) {
            let node = &nodes[idx];
            let is_collapsed = node.is_dir && collapsed.contains(&node.path);
            if node.is_dir {
                all_dirs.push(node.path.clone());
            }
            rows.push(TreeRow {
                entry_idx: node.entry_idx,
                path: if node.is_dir { node.path.clone() } else { String::new() },
                depth,
                is_dir: node.is_dir,
                has_children: !node.children.is_empty(),
                collapsed: is_collapsed,
                agg_size: node.agg_size,
                agg_packed: node.agg_packed,
            });
            if node.is_dir && !is_collapsed {
                for &c in &node.children {
                    walk(c, depth + 1, nodes, collapsed, rows, all_dirs);
                }
            }
        }

        let mut nodes: Vec<TreeNode> = Vec::new();
        let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        let mut roots: Vec<usize> = Vec::new();
        for (idx, entry) in self.entries.iter().enumerate() {
            if entry.is_dir {
                let n = ensure_dir_path(&entry.name, &mut nodes, &mut index, &mut roots);
                nodes[n].entry_idx = Some(idx);
            } else {
                let parent_path = entry.name.rsplit_once('/').map(|(p, _)| p.to_string()).unwrap_or_default();
                let parent_idx = if parent_path.is_empty() {
                    None
                } else {
                    Some(ensure_dir_path(&parent_path, &mut nodes, &mut index, &mut roots))
                };
                let component = entry.name.rsplit('/').next().unwrap_or(&entry.name).to_string();
                let n = nodes.len();
                nodes.push(TreeNode {
                    component,
                    path: entry.name.clone(),
                    is_dir: false,
                    entry_idx: Some(idx),
                    children: Vec::new(),
                    agg_size: entry.size,
                    agg_packed: entry.packed,
                });
                index.insert(entry.name.clone(), n);
                match parent_idx {
                    Some(p) => nodes[p].children.push(n),
                    None => roots.push(n),
                }
            }
        }
        let roots_snapshot = roots.clone();
        for &r in &roots_snapshot {
            compute_agg(r, &mut nodes);
        }
        roots.sort_by(|&a, &b| cmp_nodes(a, b, &nodes, &self.entries, self.sort_col));
        if !self.sort_asc {
            roots.reverse();
        }
        let entries_snapshot_len = self.entries.len();
        let _ = entries_snapshot_len;
        for &r in &roots_snapshot {
            sort_children(r, &mut nodes, &self.entries, self.sort_col, self.sort_asc);
        }
        let mut rows = Vec::new();
        let mut all_dirs = Vec::new();
        for &r in &roots {
            walk(r, 0, &nodes, &self.collapsed_paths, &mut rows, &mut all_dirs);
        }
        self.tree_rows = rows;
        self.all_dir_paths = all_dirs;
    }

    fn total_uncompressed(&self, selected_only: bool) -> u64 {
        if selected_only && !self.selected.is_empty() {
            self.selected.iter().map(|&i| self.entries.get(i).map(|e| e.file_count_size()).unwrap_or(0)).sum()
        } else {
            self.entries.iter().map(|e| e.file_count_size()).sum()
        }
    }

    fn any_encrypted(&self) -> bool {
        self.entries.iter().any(|e| e.encrypted)
    }

    fn selected_names(&self) -> HashSet<String> {
        self.selected
            .iter()
            .filter_map(|&i| self.entries.get(i).map(|e| e.name.clone()))
            .collect()
    }

    fn snapshot_active_tab(&self) -> ArchiveTabState {
        let id = self.tabs.get(self.active_tab).map(|t| t.id).unwrap_or(0);
        ArchiveTabState {
            id,
            archive_path: self.archive_path.clone(),
            entries: self.entries.clone(),
            filtered: self.filtered.clone(),
            selected: self.selected.clone(),
            selection_anchor: self.selection_anchor,
            filter: self.filter.clone(),
            applied_filter: self.applied_filter.clone(),
            sort_col: self.sort_col,
            sort_asc: self.sort_asc,
            applied_sort: self.applied_sort,
            volume: self.volume.clone(),
            comment: self.comment.clone(),
            current_password: self.current_password.clone(),
            archive_password_input: self.archive_password_input.clone(),
            address_text: self.address_text.clone(),
            tree_rows: self.tree_rows.clone(),
            collapsed_paths: self.collapsed_paths.clone(),
            all_dir_paths: self.all_dir_paths.clone(),
        }
    }

    fn save_active_tab(&mut self) {
        if self.active_tab < self.tabs.len() {
            let snap = self.snapshot_active_tab();
            self.tabs[self.active_tab] = snap;
        }
    }

    fn load_tab(&mut self, tab: &ArchiveTabState) {
        self.archive_path = tab.archive_path.clone();
        self.entries = tab.entries.clone();
        self.filtered = tab.filtered.clone();
        self.selected = tab.selected.clone();
        self.selection_anchor = tab.selection_anchor;
        self.filter = tab.filter.clone();
        self.applied_filter = tab.applied_filter.clone();
        self.sort_col = tab.sort_col;
        self.sort_asc = tab.sort_asc;
        self.applied_sort = tab.applied_sort;
        self.volume = tab.volume.clone();
        self.comment = tab.comment.clone();
        self.current_password = tab.current_password.clone();
        self.archive_password_input = tab.archive_password_input.clone();
        self.address_text = tab.address_text.clone();
        self.tree_rows = tab.tree_rows.clone();
        self.collapsed_paths = tab.collapsed_paths.clone();
        self.all_dir_paths = tab.all_dir_paths.clone();
        self.preview_pw_dismissed_key = None;
    }

    fn switch_tab(&mut self, idx: usize) {
        if idx == self.active_tab || idx >= self.tabs.len() {
            return;
        }
        self.save_active_tab();
        self.active_tab = idx;
        let tab = self.tabs[idx].clone();
        self.load_tab(&tab);
        if !self.video_pinned {
            self.clear_preview_display();
        }
        self.status = match &tab.archive_path {
            Some(p) => format!(
                "Current archive: {}",
                p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
            ),
            None => "New tab.".into(),
        };
    }

    fn open_new_tab(&mut self) {
        if self.job.is_some() {
            self.status = "Wait for the current job to finish (or press Cancel).".into();
            return;
        }
        self.save_active_tab();
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        self.tabs.push(ArchiveTabState::empty(id));
        self.active_tab = self.tabs.len() - 1;
        let tab = self.tabs[self.active_tab].clone();
        self.load_tab(&tab);
        if !self.video_pinned {
            self.clear_preview_display();
        }
        if let Some(p) = self.pick_archive() {
            self.open_archive_job(p, None);
        }
    }

    fn close_tab(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        if self.job.is_some() {
            self.status = "Wait for the current job to finish (or press Cancel).".into();
            return;
        }
        if self.tabs.len() == 1 {
            self.close_archive();
            return;
        }
        let was_active = idx == self.active_tab;
        self.tabs.remove(idx);
        if idx < self.active_tab {
            self.active_tab -= 1;
        } else if was_active {
            self.active_tab = idx.min(self.tabs.len() - 1);
            let tab = self.tabs[self.active_tab].clone();
            self.load_tab(&tab);
            if !self.video_pinned {
                self.clear_preview_display();
            }
            self.status = match &tab.archive_path {
                Some(p) => format!(
                    "Current archive: {}",
                    p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
                ),
                None => "New tab.".into(),
            };
        }
    }

    fn close_archive(&mut self) {
        if self.job.is_some() {
            self.status = "Wait for the current job to finish (or press Cancel).".into();
            return;
        }
        self.purge_preview();
        let name = self
            .archive_path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        self.archive_path = None;
        self.entries.clear();
        self.filtered.clear();
        self.selected.clear();
        self.selection_anchor = None;
        self.filter.clear();
        self.volume = None;
        self.comment = None;
        self.current_password = None;
        self.archive_password_input.clear();
        self.address_text.clear();
        self.save_active_tab();
        self.status = format!("Closed {name}.");
    }

    fn toggle_favorite_current(&mut self) {
        let Some(p) = self.archive_path.clone() else { return };
        let s = p.to_string_lossy().to_string();
        if self.settings.favorites.iter().any(|f| Path::new(f) == p.as_path()) {
            self.settings.favorites.retain(|f| Path::new(f) != p.as_path());
            self.status = format!("Removed {} from Favorites.", p.display());
        } else {
            self.settings.favorites.insert(0, s);
            self.status = format!("Added {} to Favorites.", p.display());
        }
        self.save_settings();
    }

    fn open_delete_dialog(&mut self) {
        let names = self.selected_names();
        self.open_delete_dialog_names(names);
    }

    fn open_delete_dialog_names(&mut self, names: HashSet<String>) {
        if names.is_empty() {
            self.status = "Select at least one entry to delete.".into();
            return;
        }
        let mut preview: Vec<String> = names.into_iter().collect();
        preview.sort();
        self.delete_preview = preview;
        self.show_delete = true;
    }

    fn open_comment_dialog(&mut self) {
        let Some(p) = self.archive_path.clone() else { return };
        self.comment_text = zip_comment(&p).unwrap_or_default();
        self.show_comment = true;
    }

    // -- jobs ----------------------------------------------------------------

    fn spawn_job<F>(&mut self, label: &str, work: F)
    where
        F: FnOnce(mpsc::Sender<JobEvent>, Arc<AtomicBool>) + Send + 'static,
    {
        if self.job.is_some() {
            self.status = "Wait for the current job to finish (or press Cancel).".into();
            return;
        }
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel2 = cancel.clone();
        std::thread::spawn(move || work(tx, cancel2));
        self.job = Some(Job {
            label: label.to_string(),
            tab_id: self.tabs.get(self.active_tab).map(|t| t.id).unwrap_or(0),
            rx,
            cancel,
            started: Instant::now(),
            progress: ProgressEvent { done: 0, total: 0, current: String::new() },
            sample_done: 0,
            sample_time: Instant::now(),
            speed_bps: 0.0,
        });
    }

    fn apply_opened_archive(&mut self, path: PathBuf, entries: Vec<EntryInfo>, password: Option<String>) {
        let count = entries.len();
        self.archive_path = Some(path.clone());
        self.address_text = path.to_string_lossy().to_string();
        if !self.video_pinned {
            self.purge_preview();
        }
        self.collapsed_paths.clear();
        self.entries = entries;
        self.selected.clear();
        self.selection_anchor = None;
        self.filter.clear();
        self.current_password = password.clone();
        self.archive_password_input = password.unwrap_or_default();
        self.volume = volume_info(&path);
        self.comment = if detect_kind(&path) == ArchiveKind::Zip {
            zip_comment(&path)
        } else {
            None
        };
        self.recompute_filtered();
        if !self.settings.auto_expand_folders {
            self.collapsed_paths = self.all_dir_paths.iter().cloned().collect();
            self.build_tree_rows();
        }
        let p = path.to_string_lossy().to_string();
        self.settings.recent.retain(|r| r != &p);
        self.settings.recent.insert(0, p);
        self.settings.recent.truncate(10);
        self.save_settings();
        self.engine = find_external_engine();
        self.status = format!(
            "Opened {} ({} entries)",
            path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
            count
        );
        if self.pending_extract_dialog {
            self.pending_extract_dialog = false;
            self.prepare_extract_to_dialog();
        }
    }

    fn check_for_updates(&mut self, manual: bool) {
        if matches!(
            self.update_state,
            UpdateState::Checking | UpdateState::Downloading { .. }
        ) {
            return;
        }
        self.update_manual = manual;
        self.update_state = UpdateState::Checking;
        let (tx, rx) = mpsc::channel::<UpdateMsg>();
        self.update_rx = Some(rx);
        std::thread::spawn(move || {
            let r = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(fetch_latest_release)) {
                Ok(r) => r,
                Err(_) => Err("Update check failed unexpectedly".to_string()),
            };
            ole_log(&format!("update check thread result: {r:?}"));
            let _ = tx.send(UpdateMsg::Checked(r));
        });
    }

    fn download_update(&mut self) {
        let Some(rel) = self.update_release.clone() else { return };
        if matches!(self.update_state, UpdateState::Downloading { .. }) {
            return;
        }
        self.update_state = UpdateState::Downloading { done: 0, total: 0 };
        self.status = format!("Downloading BetterWinRAR v{} ...", rel.version);
        let (tx, rx) = mpsc::channel::<UpdateMsg>();
        self.update_rx = Some(rx);
        std::thread::spawn(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                download_update_file(&tx, &rel)
            }))
            .unwrap_or_else(|_| Err("Update download failed unexpectedly".to_string()));
            let _ = tx.send(UpdateMsg::Downloaded(r));
        });
    }

    fn poll_updates(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.update_rx.take() else { return };
        let mut terminal = false;
        loop {
            match rx.try_recv() {
                Ok(UpdateMsg::Checked(Ok(rel))) => {
                    terminal = true;
                    if version_is_newer(&rel.version, env!("CARGO_PKG_VERSION")) {
                        let v = rel.version.clone();
                        self.update_release = Some(rel.clone());
                        self.update_state = UpdateState::Available(rel);
                        self.status =
                            format!("Update available: BetterWinRAR v{v} — Help > About to download & install.");
                    } else {
                        self.update_state = UpdateState::UpToDate;
                        if self.update_manual {
                            self.status = format!(
                                "You're up to date (BetterWinRAR v{}).",
                                env!("CARGO_PKG_VERSION")
                            );
                        }
                    }
                }
                Ok(UpdateMsg::Checked(Err(e))) => {
                    terminal = true;
                    self.update_state = UpdateState::Failed(e.clone());
                    if self.update_manual {
                        self.status = e;
                    }
                }
                Ok(UpdateMsg::DownloadProgress { done, total }) => {
                    self.update_state = UpdateState::Downloading { done, total };
                }
                Ok(UpdateMsg::Downloaded(Ok(path))) => {
                    self.apply_update_downloaded(ctx, path);
                    return;
                }
                Ok(UpdateMsg::Downloaded(Err(e))) => {
                    terminal = true;
                    self.update_state = UpdateState::Failed(format!("Download failed: {e}"));
                    self.status = format!("Update download failed: {e}");
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    terminal = true;
                    // Worker vanished without a result: don't stay stuck
                    // in Checking/Downloading forever.
                    if matches!(self.update_state, UpdateState::Checking | UpdateState::Downloading { .. }) {
                        ole_log("poll_updates: worker disconnected without result");
                        self.update_state =
                            UpdateState::Failed("Update check failed (connection lost).".to_string());
                    }
                    break;
                }
            }
        }
        if !terminal {
            self.update_rx = Some(rx);
        }
    }

    /// Hand the verified download to a detached PowerShell helper: it waits
    /// for this process to exit, replaces the exe in place, relaunches it
    /// with the original arguments, then deletes itself.
    fn apply_update_downloaded(&mut self, ctx: &egui::Context, downloaded: PathBuf) {
        let exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => {
                self.update_state = UpdateState::Failed(format!("Cannot locate app executable: {e}"));
                self.status = "Update failed: cannot locate the app executable.".into();
                return;
            }
        };
        let dir = temp_root().join("betterwinrar-update");
        if let Err(e) = std::fs::create_dir_all(&dir) {
            self.update_state = UpdateState::Failed(format!("Cannot create update folder: {e}"));
            return;
        }
        let script = dir.join("betterwinrar-updater.ps1");
        let q = |s: &str| format!("'{}'", s.replace('\'', "''"));
        let args: Vec<String> = std::env::args_os()
            .skip(1)
            .map(|a| q(&a.to_string_lossy()))
            .collect();
        let content = format!(
            "$ErrorActionPreference = 'SilentlyContinue'\n\
             Wait-Process -Id {}\n\
             Start-Sleep -Milliseconds 300\n\
             Move-Item -Force -LiteralPath {} -Destination {}\n\
             $argList = @({})\n\
             Start-Process -FilePath {} -ArgumentList $argList\n\
             Remove-Item -Force -LiteralPath $PSCommandPath -ErrorAction SilentlyContinue\n",
            std::process::id(),
            q(&downloaded.to_string_lossy()),
            q(&exe.to_string_lossy()),
            args.join(", "),
            q(&exe.to_string_lossy()),
        );
        if let Err(e) = std::fs::write(&script, content) {
            self.update_state = UpdateState::Failed(format!("Cannot write updater: {e}"));
            return;
        }
        let mut cmd = std::process::Command::new("powershell.exe");
        cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&script);
        hide_child_console(&mut cmd);
        match cmd.spawn() {
            Ok(_) => {
                self.status = "Updating... restarting BetterWinRAR.".into();
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Err(e) => {
                self.update_state =
                    UpdateState::Failed(format!("Cannot start the updater: {e}"));
                self.status = "Update failed: cannot start the updater.".into();
            }
        }
    }

    fn poll_job(&mut self) {
        let Some(mut job) = self.job.take() else { return };
        let terminal: JobEvent = loop {
            match job.rx.try_recv() {
                Ok(JobEvent::Progress(ev)) => {
                    job.progress = ev;
                    let now = Instant::now();
                    if now.duration_since(job.sample_time) >= Duration::from_millis(300) {
                        let dt = now.duration_since(job.sample_time).as_secs_f64();
                        if dt > 0.0 && job.progress.done >= job.sample_done {
                            job.speed_bps = (job.progress.done - job.sample_done) as f64 / dt;
                        }
                        job.sample_done = job.progress.done;
                        job.sample_time = now;
                    }
                }
                Ok(ev) => break ev,
                Err(mpsc::TryRecvError::Empty) => {
                    self.job = Some(job);
                    return;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.job = Some(job);
                    return;
                }
            }
        };
        // job finished; self.job stays None unless a follow-up is spawned below
        let job_tab_id = job.tab_id;
        match terminal {
            JobEvent::ArchiveOpened { path, entries, password } => {
                let active_id = self.tabs.get(self.active_tab).map(|t| t.id).unwrap_or(0);
                if active_id == job_tab_id {
                    self.apply_opened_archive(path, entries, password);
                } else {
                    // Opened in a tab that is no longer active: load that
                    // tab, apply there, save back, restore the visible tab.
                    self.save_active_tab();
                    let prev = self.active_tab;
                    match self.tabs.iter().position(|t| t.id == job_tab_id) {
                        Some(tidx) => {
                            self.active_tab = tidx;
                            let t = self.tabs[tidx].clone();
                            self.load_tab(&t);
                            self.apply_opened_archive(path, entries, password);
                            self.save_active_tab();
                            self.active_tab = prev;
                            let t2 = self.tabs[prev].clone();
                            self.load_tab(&t2);
                        }
                        None => self.apply_opened_archive(path, entries, password),
                    }
                }
            }
            JobEvent::Done { summary, open_archive, open_password, refresh_current } => {
                self.status = summary;
                if let Some(p) = open_archive {
                    self.open_archive_job(p, open_password);
                } else if refresh_current {
                    if let Some(p) = self.archive_path.clone() {
                        self.open_archive_job(p, self.current_password.clone());
                    }
                }
            }
            JobEvent::HashDone { path, hashes } => {
                self.hash_display = format!(
                    "{}\nSHA-256  {}\nMD5      {}\nSize     {} ({})",
                    path.display(),
                    hashes.sha256,
                    hashes.md5,
                    hashes.size,
                    format_bytes(hashes.size)
                );
                self.show_hash = true;
                self.status = format!("Hashed {}", path.display());
            }
            JobEvent::OpenedFile(p) => {
                match opener::open(&p) {
                    Ok(()) => self.status = format!("Opened {}", p.display()),
                    Err(e) => self.status = format!("Extracted to {} but could not open it: {e}", p.display()),
                }
            }
            JobEvent::Failed { message } => {
                if is_cancelled_err(&message) {
                    self.status = "Cancelled.".into();
                } else {
                    self.status = format!("Error: {message}");
                }
            }
            JobEvent::NeedPassword { path, message } => {
                self.pending_pw_action = Some(PendingPasswordAction::OpenArchive(path));
                self.password_input.clear();
                self.show_password_prompt = true;
                self.status = format!("Password needed: {message}");
            }
            JobEvent::Progress(_) => {}
        }
    }

    fn open_archive_job(&mut self, path: PathBuf, password: Option<String>) {
        if self.job.is_some() {
            self.status = "Wait for the current job to finish (or press Cancel).".into();
            return;
        }
        self.status = format!("Opening {} ...", path.display());
        self.spawn_job("Opening archive", move |tx, _cancel| {
            let pw = password.clone();
            match list_entries(&path, pw.as_deref()) {
                Ok(entries) => {
                    let _ = tx.send(JobEvent::ArchiveOpened { path, entries, password });
                }
                Err(e) => {
                    let lower = e.to_lowercase();
                    let needs_pw = pw.as_deref().map(|p| p.is_empty()).unwrap_or(true)
                        && (lower.contains("password")
                            || lower.contains("encrypted")
                            || lower.contains("decrypt")
                            || matches!(detect_kind(&path), ArchiveKind::SevenZ | ArchiveKind::External));
                    if needs_pw {
                        let _ = tx.send(JobEvent::NeedPassword { path, message: e });
                    } else {
                        let _ = tx.send(JobEvent::Failed { message: e });
                    }
                }
            }
        });
    }

    // -- password handling ----------------------------------------------------

    fn ensure_password(&mut self, action: PendingPasswordAction) -> bool {
        if self.any_encrypted() && self.current_password.as_deref().map(|p| p.is_empty()).unwrap_or(true) {
            self.pending_pw_action = Some(action);
            self.password_input.clear();
            self.show_password_prompt = true;
            self.status = "This archive is password-protected — enter the password.".into();
            false
        } else {
            true
        }
    }

    fn submit_password(&mut self, ctx: &egui::Context) {
        let pw = self.password_input.clone();
        self.show_password_prompt = false;
        if pw.is_empty() {
            self.dismiss_preview_password_prompt();
            self.pending_pw_action = None;
            self.password_input.clear();
            return;
        }
        self.current_password = Some(pw.clone());
        self.archive_password_input = pw.clone();
        self.password_input.clear();
        // This one password unlocks the whole archive: forget every
        // earlier preview failure so all files can preview now.
        self.clear_preview_password_failures();
        match self.pending_pw_action.take() {
            Some(PendingPasswordAction::OpenArchive(p)) => self.open_archive_job(p, Some(pw)),
            Some(PendingPasswordAction::Extract { dest, smart, open_after, selected, force_space }) => {
                self.begin_extract(dest, smart, open_after, selected, force_space, None)
            }
            Some(PendingPasswordAction::Test) => self.dispatch_test(),
            Some(PendingPasswordAction::OpenEntry(name)) => self.dispatch_open_entry(name),
            Some(PendingPasswordAction::Preview(name)) => {
                if let Some(idx) = self.entries.iter().position(|e| e.name == name) {
                    self.start_preview(ctx, idx);
                }
            }
            None => {
                if let Some(p) = self.archive_path.clone() {
                    self.open_archive_job(p, Some(pw));
                }
            }
        }
    }

    // -- extract --------------------------------------------------------------

    fn request_extract(
        &mut self,
        dest: PathBuf,
        smart: bool,
        open_after: bool,
        selected: Option<HashSet<String>>,
        force_space: bool,
    ) {
        if !self.ensure_password(PendingPasswordAction::Extract {
            dest: dest.clone(),
            smart,
            open_after,
            selected: selected.clone(),
            force_space,
        }) {
            return;
        }
        self.begin_extract(dest, smart, open_after, selected, force_space, None);
    }

    fn begin_extract(
        &mut self,
        dest: PathBuf,
        smart: bool,
        open_after: bool,
        selected: Option<HashSet<String>>,
        force_space: bool,
        policy_override: Option<OverwritePolicy>,
    ) {
        let Some(archive) = self.archive_path.clone() else { return };
        if self.job.is_some() {
            self.status = "Wait for the current job to finish (or press Cancel).".into();
            return;
        }
        // low-disk-space pre-check (HatchZip-style): refuse before touching anything
        let needed = match &selected {
            Some(names) => self
                .entries
                .iter()
                .filter(|e| names.contains(&e.name))
                .map(|e| e.file_count_size())
                .sum::<u64>(),
            None => self.total_uncompressed(false),
        };
        if !force_space && needed > 0 {
            if let Some(free) = free_space(&dest) {
                if free < needed + needed / 20 {
                    self.status = format!(
                        "Not enough free space in {}: need about {} free, only {} available. Extraction refused before touching anything.",
                        dest.display(),
                        format_bytes(needed),
                        format_bytes(free)
                    );
                    return;
                }
            }
        }
        // overwrite conflicts (Ask mode)
        let policy = if let Some(p) = policy_override {
            p
        } else if self.overwrite_choice == OverwriteChoice::Ask {
            let strip = if smart { smart_prefix(&self.entries) } else { None };
            let conflicts = self
                .entries
                .iter()
                .filter(|e| !e.is_dir)
                .filter(|e| selected.as_ref().map(|s| s.contains(&e.name)).unwrap_or(true))
                .filter(|e| {
                    let eff = strip
                        .as_ref()
                        .and_then(|p| e.name.strip_prefix(p.as_str()))
                        .unwrap_or(&e.name);
                    safe_join(&dest, eff).map(|p| p.exists()).unwrap_or(false)
                })
                .count();
            if conflicts > 0 {
                self.pending_extract = Some(PendingExtract {
                    dest,
                    smart,
                    open_after,
                    selected,
                    conflicts,
                });
                self.show_overwrite = true;
                return;
            }
            OverwritePolicy::Overwrite
        } else if self.overwrite_choice == OverwriteChoice::Skip {
            OverwritePolicy::Skip
        } else {
            OverwritePolicy::Overwrite
        };

        let password = self.current_password.clone();
        let dest_for_job = dest.clone();
        self.spawn_job("Extracting", move |tx, cancel| {
            let txp = tx.clone();
            let mut prog = move |ev: ProgressEvent| {
                let _ = txp.send(JobEvent::Progress(ev));
            };
            let opts = ExtractOptions {
                password,
                smart,
                overwrite: policy,
                selected,
            };
            match extract_archive(&archive, &dest_for_job, &opts, &cancel, &mut prog) {
                Ok(rep) => {
                    if open_after {
                        let _ = opener::open(&dest_for_job);
                    }
                    let mut summary = format!(
                        "Extracted {} files to {} ({} skipped",
                        rep.extracted,
                        dest_for_job.display(),
                        rep.skipped
                    );
                    if !rep.failed.is_empty() {
                        summary.push_str(&format!(", {} FAILED: ", rep.failed.len()));
                        summary.push_str(&rep.failed.iter().take(3).cloned().collect::<Vec<_>>().join("; "));
                    }
                    summary.push(')');
                    let _ = tx.send(JobEvent::Done {
                        summary,
                        open_archive: None,
                        open_password: None,
                        refresh_current: false,
                    });
                }
                Err(e) => {
                    let _ = tx.send(JobEvent::Failed { message: e });
                }
            }
        });
    }

    fn extract_here(&mut self, selected: Option<HashSet<String>>) {
        let Some(archive) = self.archive_path.clone() else { return };
        let dest = archive.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."));
        let smart = self.extract_smart;
        let open_after = false;
        self.request_extract(dest, smart, open_after, selected, false);
    }

    // -- test -----------------------------------------------------------------

    fn dispatch_test(&mut self) {
        let Some(archive) = self.archive_path.clone() else { return };
        let password = self.current_password.clone();
        self.spawn_job("Testing archive", move |tx, cancel| {
            let txp = tx.clone();
            let mut prog = move |ev: ProgressEvent| {
                let _ = txp.send(JobEvent::Progress(ev));
            };
            match test_archive(&archive, password.as_deref(), &cancel, &mut prog) {
                Ok(rep) => {
                    let summary = if rep.bad.is_empty() {
                        format!("Test OK: {} entries verified (decompressed and checked, nothing written).", rep.checked)
                    } else {
                        format!(
                            "Test FAILED: {} bad entries: {}",
                            rep.bad.len(),
                            rep.bad.iter().take(3).cloned().collect::<Vec<_>>().join("; ")
                        )
                    };
                    let _ = tx.send(JobEvent::Done {
                        summary,
                        open_archive: None,
                        open_password: None,
                        refresh_current: false,
                    });
                }
                Err(e) => {
                    let _ = tx.send(JobEvent::Failed { message: e });
                }
            }
        });
    }

    fn request_test(&mut self) {
        if self.ensure_password(PendingPasswordAction::Test) {
            self.dispatch_test();
        }
    }

    // -- open single entry ------------------------------------------------------

    fn dispatch_open_entry(&mut self, name: String) {
        let Some(archive) = self.archive_path.clone() else { return };
        let password = self.current_password.clone();
        self.spawn_job("Extracting entry", move |tx, _cancel| {
            match extract_entry_to_temp(&archive, &name, password.as_deref()) {
                Ok(p) => {
                    let _ = tx.send(JobEvent::OpenedFile(p));
                }
                Err(e) => {
                    let _ = tx.send(JobEvent::Failed { message: e });
                }
            }
        });
    }

    fn open_entry_by_index(&mut self, idx: usize) {
        let Some(entry) = self.entries.get(idx).cloned() else { return };
        if entry.is_dir {
            return;
        }
        if !self.ensure_password(PendingPasswordAction::OpenEntry(entry.name.clone())) {
            return;
        }
        self.dispatch_open_entry(entry.name.clone());
    }

    // -- file pickers -----------------------------------------------------------

    fn pick_archive(&self) -> Option<PathBuf> {
        rfd::FileDialog::new()
            .set_title("Open archive")
            .add_filter("Archives", ARCHIVE_FILTER_EXTS)
            .add_filter("All files", &["*"])
            .pick_file()
    }

    fn open_create_dialog(&mut self, inputs: Vec<PathBuf>, add_mode: bool) {
        self.create_add_mode = add_mode;
        self.create_inputs = inputs;
        self.create_password.clear();
        self.create_password2.clear();
        if !add_mode {
            if let Some(first) = self.create_inputs.first().cloned() {
                let parent = first.parent().map(|p| p.to_path_buf()).unwrap_or_default();
                let stem = first
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "archive".into());
                let name = if self.create_inputs.len() == 1 && first.is_file() {
                    format!("{stem}.zip")
                } else {
                    format!("{stem}.zip")
                };
                self.create_dest = parent.join(name).to_string_lossy().to_string();
            }
            self.create_format = CreateFormat::Zip;
        }
        self.show_create = true;
    }

    fn preview_allowed(&self, kind: PreviewKind) -> bool {
        match kind {
            PreviewKind::Image => self.settings.preview_image,
            PreviewKind::Video => self.settings.preview_video,
            PreviewKind::Audio => self.settings.preview_audio,
        }
    }

    fn on_preview_toggled(&mut self, kind: PreviewKind) {
        self.save_settings();
        if !self.preview_allowed(kind) {
            self.stop_audio();
            self.clear_preview_display();
        }
    }

    fn ensure_audio_worker(&mut self) {
        if self.audio_cmd_tx.is_none() {
            let (cmd_tx, cmd_rx) = mpsc::channel::<AudioCmd>();
            let (state_tx, state_rx) = mpsc::channel::<AudioState>();
            self.audio_cmd_tx = Some(cmd_tx);
            self.audio_state_rx = Some(state_rx);
            std::thread::spawn(move || Self::audio_worker_loop(cmd_rx, state_tx));
        }
    }

    fn start_drag_out(&mut self, candidate: usize) {
        let Some(archive) = self.archive_path.clone() else { return };
        let indices: Vec<usize> = if self.selected.contains(&candidate) {
            self.selected.iter().cloned().collect()
        } else {
            self.selected.clear();
            self.selected.insert(candidate);
            self.selection_anchor = Some(candidate);
            vec![candidate]
        };
        let names_vec: Vec<String> = indices
            .iter()
            .filter_map(|&i| self.entries.get(i).map(|e| e.name.clone()))
            .collect();
        if names_vec.is_empty() {
            return;
        }
        self.drag_out_started = true;
        self.drag_out_ready = false;
        self.drag_out_pending_drop = false;
        ole_log(&format!("drag_out extraction start: {} file(s)", names_vec.len()));
        self.drag_out_paths.clear();
        let (tx, rx) = mpsc::channel();
        self.drag_out_rx = Some(rx);
        let password = self.current_password.clone();
        std::thread::spawn(move || {
            let dir = temp_root().join("betterwinrar-dragout");
            let _ = std::fs::remove_dir_all(&dir);
            let result = (|| -> Result<Vec<PathBuf>, String> {
                std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                let sel: HashSet<String> = names_vec.iter().cloned().collect();
                let opts = ExtractOptions {
                    password,
                    smart: false,
                    overwrite: OverwritePolicy::Overwrite,
                    selected: Some(sel),
                };
                let cancel = AtomicBool::new(false);
                let mut prog = |_ev: ProgressEvent| {};
                extract_archive(&archive, &dir, &opts, &cancel, &mut prog)?;
                let mut paths = Vec::new();
                for n in &names_vec {
                    if let Ok(p) = safe_join(&dir, n) {
                        if p.exists() {
                            paths.push(p);
                        }
                    }
                }
                if paths.is_empty() {
                    Err("No files were extracted for drag-out".into())
                } else {
                    Ok(paths)
                }
            })();
            let _ = tx.send(result);
        });
    }

    fn end_drag_out_session(&mut self) {
        self.drag_out_started = false;
        self.drag_out_ole_started = false;
        self.drag_out_pending_drop = false;
        self.drag_out_press_pos = None;
        self.drag_out_press_entry = None;
        self.drag_out_rx = None;
        self.drag_out_ready = false;
        self.drag_out_paths.clear();
    }

    fn finish_drag_out_ole(&mut self) {
        self.drag_out_ole_started = true;
        self.drag_out_pending_drop = false;
        let n = self.drag_out_paths.len();
        ole_log(&format!(
            "poll_drag_out starting OLE drag: {n} file(s), hwnd=0x{:X}",
            self.drag_hwnd
        ));
        let result = run_ole_drag(self.drag_out_paths.clone());
        ole_log(&format!("poll_drag_out OLE result: {result:?}"));
        match result {
            Ok(true) => {
                self.status = format!("Dropped {n} file(s) into Explorer.");
            }
            Ok(false) => {
                // WM_DROPFILES is ignored by modern Explorer (tested on
                // Win11), so the clipboard paste copy is the fallback.
                self.status = match set_clipboard_files(&self.drag_out_paths) {
                    Ok(()) => format!("Drag cancelled. Copied {n} file(s) - paste in Explorer (Ctrl+V)."),
                    Err(e) => format!("Drag cancelled; clipboard copy also failed: {e}"),
                };
            }
            Err(e) => {
                self.status = match set_clipboard_files(&self.drag_out_paths) {
                    Ok(()) => format!("{e} Copied {n} file(s) to the clipboard instead - paste in Explorer (Ctrl+V)."),
                    Err(ce) => format!("{e}; clipboard copy also failed: {ce}"),
                };
            }
        }
        self.end_drag_out_session();
    }

    fn poll_drag_out(&mut self, ctx: &egui::Context) {
        // Once temp extraction is ready and the user is still holding the
        // button, start the real OLE drag. This blocks in DoDragDrop's
        // modal loop on this (UI) thread until the user drops or cancels,
        // exactly like native drag sources do.
        if self.drag_out_started
            && self.drag_out_ready
            && !self.drag_out_ole_started
            && !self.drag_out_pending_drop
            && ctx.input(|i| i.pointer.primary_down())
        {
            self.finish_drag_out_ole();
            return;
        }
        // Keep frames coming while a drag-out extraction is in flight, so
        // the OLE drag starts promptly even if the mouse stops moving.
        if self.drag_out_started
            && !self.drag_out_ready
            && (self.drag_out_pending_drop || ctx.input(|i| i.pointer.primary_down()))
        {
            ctx.request_repaint();
        }
        if let Some(rx) = &self.drag_out_rx {
            match rx.try_recv() {
                Ok(Ok(paths)) => {
                    self.drag_out_rx = None;
                    ole_log(&format!("drag_out extraction ready: {} file(s)", paths.len()));
                    self.drag_out_paths = paths;
                    self.drag_out_ready = true;
                }
                Ok(Err(e)) => {
                    self.drag_out_rx = None;
                    self.drag_out_ready = false;
                    let was_pending = self.drag_out_pending_drop;
                    self.status = e;
                    if was_pending {
                        self.end_drag_out_session();
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.drag_out_rx = None;
                }
            }
        }
        // Fast flick released outside before extraction finished: once
        // ready, drop at the cursor's current position (still outside).
        if self.drag_out_pending_drop && self.drag_out_ready {
            self.drag_out_pending_drop = false;
            let inside = raw_pointer_pos(ctx)
                .map(|p| ctx.screen_rect().contains(p))
                .unwrap_or(false);
            let pressed = ctx.input(|i| i.pointer.primary_down());
            if inside || pressed {
                ole_log("drag_out pending drop cancelled (pointer back inside / pressed)");
                self.end_drag_out_session();
                self.status = "Drag cancelled.".into();
            } else {
                ole_log("drag_out pending drop: starting OLE at cursor");
                self.finish_drag_out_ole();
            }
        }
    }

    fn stop_video_stream(&mut self) {
        // dropping the receiver ends the worker's send loop, which kills ffmpeg
        self.video_frame_rx = None;
        self.video_paused = false;
        self.video_frames_shown = 0;
        if let Some(tx) = &self.audio_cmd_tx {
            let _ = tx.send(AudioCmd::Stop);
        }
        self.audio_playing = false;
        self.audio_has_sink = false;
        self.audio_starting = false;
        self.audio_pos_cached = None;
    }

    fn toggle_video_stream(&mut self) {
        if self.video_frame_rx.is_some() {
            self.video_paused = !self.video_paused;
            // Pause/resume the audio sink too, otherwise sound keeps
            // playing (and drifts ahead) while the picture is frozen.
            if let Some(tx) = &self.audio_cmd_tx {
                let _ = tx.send(if self.video_paused {
                    AudioCmd::Pause
                } else {
                    AudioCmd::Resume
                });
            }
            ole_log(&format!("toggle_video_stream paused={}", self.video_paused));
            if !self.video_paused {
                self.video_next_at = Instant::now();
            }
            return;
        }
        self.start_video_stream_at(0.0);
    }

    fn seek_video_to(&mut self, target_secs: f64) {
        let dur = self.preview_duration.unwrap_or(0.0);
        if dur <= 0.0 {
            return;
        }
        let t = target_secs.clamp(0.0, dur);
        self.start_video_stream_at(t);
    }

    fn start_video_stream_at(&mut self, offset_secs: f64) {
        let Some(path) = self.preview_file_path.clone() else {
            self.status = "Video preview: no extracted file available.".into();
            return;
        };
        let ffmpeg = find_media_tool("ffmpeg");
        // Without ffmpeg we use Media Foundation (Windows built-in codecs)
        // instead; only if neither can decode this file do we hand it to the
        // default player.
        #[cfg(not(windows))]
        if ffmpeg.is_none() {
            match opener::open(&path) {
                Ok(()) => self.status = "Playing in your default player. (Install ffmpeg to get in-preview video playback.)".into(),
                Err(e) => self.status = format!("Cannot play video: {e}"),
            }
            return;
        }
        #[cfg(windows)]
        if ffmpeg.is_none() {
            let mf_ok = mf_probe(&path).map(|i| i.width > 0).unwrap_or(false);
            if !mf_ok {
                match opener::open(&path) {
                    Ok(()) => self.status = "Playing in your default player. (This format's codec isn't available for in-preview playback.)".into(),
                    Err(e) => self.status = format!("Cannot play video: {e}"),
                }
                return;
            }
        }
        // stop any current stream first (kills old ffmpeg processes via
        // dropping the frame receiver / stopping the audio sink)
        self.stop_video_stream();
        let (sw0, sh0) = probe_video_dims(&path)
            .map(|(w, h)| downscale_dims(w, h, 640))
            .filter(|(w, h)| *w >= 16 && *h >= 16)
            .unwrap_or((640, 360));
        let (sw, sh) = (sw0 - (sw0 % 2), sh0 - (sh0 % 2));
        let seek_args: Vec<String> = if offset_secs > 0.05 {
            vec!["-ss".to_string(), format!("{offset_secs:.3}")]
        } else {
            Vec::new()
        };
        // audio: ffmpeg (or Media Foundation) -> raw PCM pipe -> rodio sink
        self.ensure_audio_worker();
        if let Some(ffmpeg) = ffmpeg.clone() {
        {
            let (atx, arx) = mpsc::sync_channel::<Vec<i16>>(64);
            let ffmpeg_a = ffmpeg.clone();
            let path_a = path.clone();
            let seek_a = seek_args.clone();
            std::thread::spawn(move || {
                use std::io::Read as _;
                let mut cmd = std::process::Command::new(&ffmpeg_a);
                cmd.args(["-hide_banner", "-loglevel", "error"])
                    .args(&seek_a)
                    .arg("-i")
                    .arg(&path_a)
                    .args(["-vn", "-f", "s16le", "-ac", "2", "-ar", "48000", "-"])
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::null());
                hide_child_console(&mut cmd);
                let mut child = match cmd.spawn() {
                    Ok(c) => c,
                    Err(_) => return,
                };
                let mut stdout = match child.stdout.take() {
                    Some(s) => s,
                    None => {
                        let _ = child.kill();
                        return;
                    }
                };
                let mut buf = vec![0u8; 8192];
                loop {
                    match stdout.read_exact(&mut buf) {
                        Ok(()) => {
                            let samples: Vec<i16> = buf
                                .chunks_exact(2)
                                .map(|c| i16::from_le_bytes([c[0], c[1]]))
                                .collect();
                            if atx.send(samples).is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                let _ = child.kill();
                let _ = child.wait();
            });
            if let Some(tx) = &self.audio_cmd_tx {
                let _ = tx.send(AudioCmd::PlayForVideo { rx: arx, muted: self.video_muted });
            }
        }
        } else {
            #[cfg(windows)]
            {
                let (atx, arx) = mpsc::sync_channel::<Vec<i16>>(64);
                let path_a = path.clone();
                std::thread::spawn(move || mf_stream_audio_pcm(&path_a, offset_secs, &atx));
                if let Some(tx) = &self.audio_cmd_tx {
                    let _ = tx.send(AudioCmd::PlayForVideo { rx: arx, muted: self.video_muted });
                }
            }
        }
        // video frames
        let (tx, rx) = mpsc::sync_channel::<VideoMsg>(8);
        self.video_frame_rx = Some(rx);
        self.video_dims = [sw, sh];
        self.video_paused = false;
        self.video_frames_shown = (offset_secs * 30.0) as u32;
        self.video_next_at = Instant::now();
        self.status = "Playing video preview...".into();
        if let Some(ffmpeg) = ffmpeg.clone() {
        std::thread::spawn(move || {
            use std::io::Read as _;
            let vf = format!("fps=30,scale={sw}:{sh}");
            let mut cmd = std::process::Command::new(&ffmpeg);
            cmd.args(["-hide_banner", "-loglevel", "error"])
                .args(&seek_args)
                .arg("-i")
                .arg(&path)
                .args(["-vf", &vf, "-f", "rawvideo", "-pix_fmt", "rgba", "-"])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null());
            hide_child_console(&mut cmd);
            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(_) => return,
            };
            let mut stdout = match child.stdout.take() {
                Some(s) => s,
                None => {
                    let _ = child.kill();
                    return;
                }
            };
            let frame_size = (sw * sh * 4) as usize;
            let mut buf = vec![0u8; frame_size];
            loop {
                match stdout.read_exact(&mut buf) {
                    Ok(()) => {
                        if tx.send(VideoMsg::Frame(buf.clone())).is_err() {
                            break;
                        }
                    }
                    Err(_) => {
                        let _ = tx.send(VideoMsg::Ended);
                        break;
                    }
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        });
        } else {
            #[cfg(windows)]
            {
                let path_v = path.clone();
                std::thread::spawn(move || mf_stream_video(&path_v, offset_secs, sw, sh, &tx));
            }
        }
    }
    fn stop_audio(&mut self) {
        if let Some(tx) = &self.audio_cmd_tx {
            let _ = tx.send(AudioCmd::Stop);
        }
        self.audio_playing = false;
        self.audio_has_sink = false;
        self.audio_starting = false;
        self.audio_pos_cached = None;
    }


    fn toggle_audio(&mut self) {
        if self.audio_has_sink {
            if self.audio_playing {
                if let Some(tx) = &self.audio_cmd_tx {
                    let _ = tx.send(AudioCmd::Pause);
                }
                self.audio_playing = false;
                self.status = "Audio paused.".into();
            } else {
                if let Some(tx) = &self.audio_cmd_tx {
                    let _ = tx.send(AudioCmd::Resume);
                }
                self.audio_playing = true;
                self.status = "Audio playing.".into();
            }
            return;
        }
        if self.audio_starting {
            self.status = "Starting audio...".into();
            return;
        }
        let Some(path) = self.preview_file_path.clone() else {
            self.status = "Audio preview: no extracted file available to play.".into();
            return;
        };
        // Device creation + decoding run on a dedicated worker thread that
        // owns the rodio stream/sink for its whole lifetime (cpal streams
        // are not Send); the UI only exchanges commands/state with it.
        self.ensure_audio_worker();
        if let Some(tx) = &self.audio_cmd_tx {
            let _ = tx.send(AudioCmd::Play(path));
        }
        self.audio_starting = true;
        self.status = "Starting audio...".into();
    }

    fn audio_worker_loop(rx: mpsc::Receiver<AudioCmd>, tx: mpsc::Sender<AudioState>) {
        let mut stream_handle: Option<(rodio::OutputStream, rodio::OutputStreamHandle)> = None;
        let mut sink: Option<rodio::Sink> = None;
        let mut temp_wav: Option<PathBuf> = None;
        loop {
            match rx.recv_timeout(Duration::from_millis(250)) {
                Ok(AudioCmd::PlayForVideo { rx, muted }) => {
                    if stream_handle.is_none() {
                        match rodio::OutputStream::try_default() {
                            Ok(pair) => stream_handle = Some(pair),
                            Err(e) => {
                                let _ = tx.send(AudioState::Error(format!("No audio output device: {e}")));
                                continue;
                            }
                        }
                    }
                    let handle = &stream_handle.as_ref().unwrap().1;
                    match rodio::Sink::try_new(handle) {
                        Ok(new_sink) => {
                            if let Some(old) = sink.take() {
                                old.stop();
                            }
                            new_sink.set_volume(if muted { 0.0 } else { 1.0 });
                            new_sink.append(PipeAudioSource { rx, buf: std::collections::VecDeque::new() });
                            new_sink.play();
                            sink = Some(new_sink);
                            let _ = tx.send(AudioState::Started);
                        }
                        Err(e) => {
                            let _ = tx.send(AudioState::Error(format!("Cannot play audio: {e}")));
                        }
                    }
                }
                Ok(AudioCmd::SetVolume(v)) => {
                    if let Some(s) = &sink {
                        s.set_volume(v);
                    }
                }
                Ok(AudioCmd::Play(path)) => {
                    if stream_handle.is_none() {
                        match rodio::OutputStream::try_default() {
                            Ok(pair) => stream_handle = Some(pair),
                            Err(e) => {
                                let _ = tx.send(AudioState::Error(format!("No audio output device: {e}")));
                                continue;
                            }
                        }
                    }
                    if let Some(old_wav) = temp_wav.take() {
                        let _ = std::fs::remove_file(old_wav);
                    }
                    // Direct decode, panic-guarded: rodio 0.19's
                    // Symphonia/ISOMP4 adapter can panic during init on
                    // some M4A files (unreachable seek error).
                    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        std::fs::File::open(&path)
                            .map_err(|e| format!("Cannot open audio file: {e}"))
                            .and_then(|f| {
                                rodio::Decoder::new(std::io::BufReader::new(f))
                                    .map_err(|e| format!("Cannot decode audio: {e}"))
                            })
                    }));
                    let (mut source, mut decode_err) = match caught {
                        Ok(Ok(s)) => (Some(s), None),
                        Ok(Err(e)) => (None, Some(e)),
                        Err(_) => (None, Some("audio decoder crashed for this format".to_string())),
                    };
                    if source.is_none() {
                        // Native fallback: decode to WAV via Media Foundation
                        // (Windows built-in AAC/WMA/MP3 codecs; no ffmpeg needed).
                        #[cfg(windows)]
                        {
                            let wav_path = path.with_extension("bwr-decoded.wav");
                            if mf_decode_audio_to_wav(&path, &wav_path) {
                                match std::fs::File::open(&wav_path)
                                    .map_err(|e| format!("Cannot open MF-decoded audio: {e}"))
                                    .and_then(|f| {
                                        rodio::Decoder::new(std::io::BufReader::new(f))
                                            .map_err(|e| format!("Cannot decode MF-decoded audio: {e}"))
                                    }) {
                                    Ok(s2) => {
                                        source = Some(s2);
                                        temp_wav = Some(wav_path);
                                    }
                                    Err(e2) => {
                                        decode_err = Some(e2);
                                        let _ = std::fs::remove_file(&wav_path);
                                    }
                                }
                            }
                        }
                    }
                    if source.is_none() {
                        // Transcode fallback via ffmpeg (modest files only):
                        // covers AAC/M4A when the rodio adapter fails, Opus, WMA.
                        let size_ok = std::fs::metadata(&path)
                            .map(|m| m.len() <= 64 * 1024 * 1024)
                            .unwrap_or(false);
                        if size_ok {
                            if let Some(ffmpeg) = find_media_tool("ffmpeg") {
                                let wav_path = path.with_extension("bwr-decoded.wav");
                                let mut cmd = std::process::Command::new(&ffmpeg);
                                cmd.args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
                                    .arg(&path)
                                    .arg(&wav_path);
                                hide_child_console(&mut cmd);
                                let ok = cmd.output().map(|o| o.status.success()).unwrap_or(false)
                                    && wav_path.is_file();
                                if ok {
                                    match std::fs::File::open(&wav_path)
                                        .map_err(|e| format!("Cannot open transcoded audio: {e}"))
                                        .and_then(|f| {
                                            rodio::Decoder::new(std::io::BufReader::new(f))
                                                .map_err(|e| format!("Cannot decode transcoded audio: {e}"))
                                        }) {
                                        Ok(s2) => {
                                            source = Some(s2);
                                            temp_wav = Some(wav_path);
                                        }
                                        Err(e2) => {
                                            decode_err = Some(e2);
                                            let _ = std::fs::remove_file(&wav_path);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    match source {
                        Some(source) => {
                            let handle = &stream_handle.as_ref().unwrap().1;
                            match rodio::Sink::try_new(handle) {
                                Ok(new_sink) => {
                                    if let Some(old) = sink.take() {
                                        old.stop();
                                    }
                                    new_sink.append(source);
                                    new_sink.play();
                                    sink = Some(new_sink);
                                    let _ = tx.send(AudioState::Started);
                                }
                                Err(e) => {
                                    let _ = tx.send(AudioState::Error(format!("Cannot play audio: {e}")));
                                }
                            }
                        }
                        None => {
                            // No in-app decode path worked: OS default player.
                            let e = decode_err.unwrap_or_else(|| "Cannot decode audio".to_string());
                            match opener::open(&path) {
                                Ok(()) => {
                                    let _ = tx.send(AudioState::ExternalPlaying);
                                }
                                Err(open_err) => {
                                    let _ = tx.send(AudioState::Error(format!(
                                        "{e}; opening the default player also failed: {open_err}"
                                    )));
                                }
                            }
                        }
                    }
                }
                Ok(AudioCmd::Pause) => {
                    if let Some(s) = &sink {
                        s.pause();
                    }
                    let _ = tx.send(AudioState::Paused);
                }
                Ok(AudioCmd::Resume) => {
                    if let Some(s) = &sink {
                        s.play();
                    }
                    let _ = tx.send(AudioState::Started);
                }
                Ok(AudioCmd::Stop) => {
                    if let Some(s) = sink.take() {
                        s.stop();
                    }
                    if let Some(p) = temp_wav.take() {
                        let _ = std::fs::remove_file(p);
                    }
                    let _ = tx.send(AudioState::Stopped);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if let Some(s) = &sink {
                        let _ = tx.send(AudioState::Position(s.get_pos().as_secs_f64()));
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        if let Some(p) = temp_wav.take() {
            let _ = std::fs::remove_file(p);
        }
        // stream/sink dropped here -> playback stops
    }


    fn clear_preview_display(&mut self) {
        ole_log(&format!(
            "clear_preview_display entry={:?} fs={} closed_for={:?}",
            self.preview_entry, self.video_fullscreen, self.preview_closed_for
        ));
        self.stop_audio();
        self.stop_video_stream();
        self.preview_entry = None;
        // A fresh hover (after leaving the entry) may ask for the
        // password again - only an explicit dismiss while still
        // hovering suppresses it, and that ends here.
        self.preview_pw_dismissed_key = None;
        self.preview_state = PreviewState::Idle;
        self.preview_frames.clear();
        self.preview_delays.clear();
        self.preview_dims.clear();
        self.preview_frame_idx = 0;
        self.preview_kind = PreviewKind::Image;
        self.preview_file_path = None;
        self.preview_duration = None;
        self.preview_source_idx = None;
        self.preview_overlay_rect = None;
        self.preview_pos = None;
        self.video_fullscreen = false;
        self.video_pinned = false;
        self.preview_reanchor = false;
        self.preview_keep_until = None;
    }

    /// Instant close via the preview's X button: stop playback and forget
    /// the preview, suppressing an immediate re-open while the pointer is
    /// still over the same entry (moving off and back re-arms hover).
    fn close_preview(&mut self) {
        ole_log("close_preview called");
        self.preview_closed_for = self.preview_entry.clone();
        self.preview_hover_entry = None;
        self.clear_preview_display();
        self.status = "Preview closed.".into();
    }

    /// Delete temp-extracted preview files from disk and forget them.
    /// Called when an archive is closed or another one is opened.
    fn apply_temp_dir(&mut self, new_dir: String) {
        // purge caches in the OLD root first, then switch roots
        self.purge_preview();
        let trimmed = new_dir.trim().to_string();
        self.settings.temp_dir = trimmed.clone();
        self.temp_dir_applied = trimmed.clone();
        if trimmed.is_empty() {
            set_temp_root(std::env::temp_dir());
        } else {
            let p = PathBuf::from(&trimmed);
            if let Err(e) = std::fs::create_dir_all(&p) {
                self.status = format!("Cannot create temporary folder {}: {e}", p.display());
            }
            set_temp_root(p);
        }
        self.save_settings();
    }

    fn preview_key_for(&self, entry_name: &str) -> Option<String> {
        self.archive_path
            .as_ref()
            .map(|a| format!("{}|{}", a.display(), entry_name))
    }

    /// Remember that the user dismissed the password prompt for the
    /// pending Preview action, so we don't nag again while they are
    /// still hovering that entry. Leaving and re-hovering clears this
    /// (via clear_preview_display), so the prompt can show again then.
    fn dismiss_preview_password_prompt(&mut self) {
        let preview_name = match &self.pending_pw_action {
            Some(PendingPasswordAction::Preview(name)) => Some(name.clone()),
            _ => None,
        };
        if let Some(name) = preview_name {
            if let Some(key) = self.preview_key_for(&name) {
                self.preview_pw_dismissed_key = Some(key);
            }
        }
    }

    fn cancel_password_prompt(&mut self) {
        self.dismiss_preview_password_prompt();
        self.pending_pw_action = None;
        self.password_input.clear();
        self.show_password_prompt = false;
    }

    /// A password was just entered/changed (dialog or top Password
    /// field): every earlier preview failure for this archive may now
    /// succeed, so forget them all - one password unlocks all files.
    fn clear_preview_password_failures(&mut self) {
        self.preview_failed_keys.clear();
        self.preview_pw_dismissed_key = None;
    }

    fn purge_preview(&mut self) {
        purge_preview_cache();
        self.preview_mem_cache.clear();
        self.preview_rx = None;
        self.preview_failed_keys.clear();
        self.preview_pw_dismissed_key = None;
        self.preview_hover_entry = None;
        self.clear_preview_display();
    }

    /// Does this preview-extraction failure look like a missing/wrong
    /// password (as opposed to a corrupt entry or unsupported codec)?
    fn looks_like_password_failure(
        message: &str,
        entry_encrypted: bool,
        any_encrypted: bool,
        kind: ArchiveKind,
    ) -> bool {
        let m = message.to_lowercase();
        if m.contains("password")
            || m.contains("encrypted")
            || m.contains("decrypt")
            || m.contains("data error")
            || m.contains("headers error")
        {
            return true;
        }
        // Built-in ZIP/7z extraction reports per-entry failures inside
        // its report instead of erroring, so the preview cache helper
        // surfaces them only as a missing staged file. With no password
        // supplied that almost always means the entry is encrypted.
        if m.contains("entry not found") {
            return entry_encrypted
                || any_encrypted
                || matches!(kind, ArchiveKind::Zip | ArchiveKind::SevenZ | ArchiveKind::External);
        }
        false
    }

    fn start_preview(&mut self, ctx: &egui::Context, entry_idx: usize) {
        let Some(entry) = self.entries.get(entry_idx).cloned() else { return };
        if entry.is_dir {
            return;
        }
        let Some(kind) = preview_kind_of(&entry.name) else { return };
        if !self.preview_allowed(kind) {
            return;
        }
        if self.video_pinned {
            return;
        }
        if ole_log_path().is_some() {
            ole_log(&format!(
                "preview start '{}' dwell={}ms",
                entry.name,
                self.hover_since.elapsed().as_millis()
            ));
        }
        self.preview_source_idx = Some(entry_idx);
        self.preview_last_seen = Instant::now();
        let Some(archive) = self.archive_path.clone() else { return };
        let key = format!("{}|{}", archive.display(), entry.name);
        if self.preview_closed_for.as_deref() == Some(key.as_str()) {
            return;
        }
        self.preview_closed_for = None;
        if self.preview_entry.as_deref() == Some(key.as_str())
            && matches!(self.preview_state, PreviewState::Loading | PreviewState::Ready)
        {
            return;
        }
        if self.preview_failed_keys.contains(&key)
            || (self
                .current_password
                .as_deref()
                .map(|p| p.is_empty())
                .unwrap_or(true)
                && self.preview_pw_dismissed_key.as_deref() == Some(key.as_str()))
        {
            self.preview_entry = Some(key);
            self.preview_state = PreviewState::Failed;
            self.preview_kind = kind;
            self.preview_title = entry.name.clone();
            return;
        }
        self.preview_entry = Some(key.clone());
        self.preview_kind = kind;
        self.preview_title = entry.name.rsplit('/').next().unwrap_or(&entry.name).to_string();
        self.preview_info = format_bytes(entry.size);
        self.preview_file_path = None;
        self.preview_duration = None;
        // in-memory cache hit: upload textures right away
        if let Some(data) = self.preview_mem_cache.get(&key).cloned() {
            self.preview_frames = build_preview_textures(ctx, &data.frames);
            self.preview_delays = data.frames.iter().map(|f| Duration::from_millis(f.delay_ms as u64)).collect();
            self.preview_dims = data.frames.iter().map(|f| [f.w, f.h]).collect();
            self.preview_info = data.info.clone();
            self.preview_kind = data.kind;
            self.preview_file_path = data.file_path.clone();
            self.preview_duration = data.duration;
            self.preview_frame_idx = 0;
            self.preview_frame_at =
                Instant::now() + self.preview_delays.first().copied().unwrap_or(Duration::from_millis(100));
            self.preview_state = PreviewState::Ready;
            return;
        }
        // Password gate: never send an encrypted entry to extraction
        // without a password - just ask for it (Extract/Test/OpenEntry
        // already do this via ensure_password; preview was missing it
        // and either failed cryptically or, for RAR via 7-Zip, hung
        // waiting on a password prompt the user could never see).
        let pw_empty = self
            .current_password
            .as_deref()
            .map(|p| p.is_empty())
            .unwrap_or(true);
        if pw_empty && (entry.encrypted || self.any_encrypted()) {
            if self.show_password_prompt {
                return;
            }
            self.preview_info = "Password needed to preview this file.".into();
            self.preview_state = PreviewState::Failed;
            self.pending_pw_action = Some(PendingPasswordAction::Preview(entry.name.clone()));
            self.password_input.clear();
            self.show_password_prompt = true;
            self.status = "This file is password-protected — enter the password to preview it.".into();
            return;
        }
        // While any password prompt is on screen, don't spawn new
        // preview extractions (they would fail and re-trigger prompts).
        if self.show_password_prompt {
            return;
        }
        self.preview_attempt_used_empty = pw_empty;
        self.preview_state = PreviewState::Loading;
        let (tx, rx) = mpsc::channel();
        self.preview_rx = Some(rx);
        let entry_name = entry.name.clone();
        let password = self.current_password.clone();
        std::thread::spawn(move || {
            let result = (|| -> Result<PreviewData, String> {
                let path = extract_entry_to_cache(&archive, &entry_name, password.as_deref())?;
                match kind {
                    PreviewKind::Image => {
                        let (frames, info) = decode_preview_file(&path, &entry_name)?;
                        Ok(PreviewData { frames, info, kind, file_path: Some(path), duration: None })
                    }
                    PreviewKind::Audio => {
                        let dur = probe_audio_duration(&path);
                        let info = match dur {
                            Some(d) => format!("Audio - {}", fmt_duration_clock(d)),
                            None => "Audio".to_string(),
                        };
                        Ok(PreviewData {
                            frames: Vec::new(),
                            info,
                            kind,
                            file_path: Some(path),
                            duration: dur,
                        })
                    }
                    PreviewKind::Video => {
                        let (frames, info, dur) = video_thumb_and_info(&path, &entry_name);
                        Ok(PreviewData {
                            frames,
                            info,
                            kind,
                            file_path: Some(path),
                            duration: dur,
                        })
                    }
                }
            })();
            match result {
                Ok(data) => {
                    let _ = tx.send(PreviewEvent::Ready { key: key.clone(), data });
                }
                Err(e) => {
                    let _ = tx.send(PreviewEvent::Failed { key, message: e });
                }
            }
        });
    }

    fn poll_preview(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.audio_state_rx {
            loop {
                match rx.try_recv() {
                    Ok(AudioState::Started) => {
                        self.audio_starting = false;
                        self.audio_has_sink = true;
                        self.audio_playing = true;
                        self.status = format!("Playing {} ...", self.preview_title);
                    }
                    Ok(AudioState::Paused) => {
                        self.audio_playing = false;
                    }
                    Ok(AudioState::Stopped) => {
                        self.audio_playing = false;
                        self.audio_has_sink = false;
                        self.audio_starting = false;
                    }
                    Ok(AudioState::Position(pos)) => {
                        self.audio_pos_cached = Some(pos);
                    }
                    Ok(AudioState::ExternalPlaying) => {
                        self.audio_starting = false;
                        self.audio_has_sink = false;
                        self.audio_playing = false;
                        self.status =
                            "Playing in your default player (this format plays externally).".into();
                    }
                    Ok(AudioState::Error(e)) => {
                        self.audio_starting = false;
                        self.audio_has_sink = false;
                        self.audio_playing = false;
                        self.status = e;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.audio_state_rx = None;
                        self.audio_cmd_tx = None;
                        if self.audio_starting {
                            self.status = "Audio playback failed (decoder stopped unexpectedly).".into();
                        }
                        self.audio_starting = false;
                        self.audio_has_sink = false;
                        self.audio_playing = false;
                        break;
                    }
                }
            }
        }
        if let Some(rx) = &self.preview_rx {
            match rx.try_recv() {
                Ok(PreviewEvent::Ready { key, data }) => {
                    let data = Arc::new(data);
                    self.preview_mem_cache.insert(key.clone(), data.clone());
                    if self.preview_entry.as_deref() == Some(key.as_str()) {
                        ole_log(&format!("preview ready '{key}'"));
                        self.preview_frames = build_preview_textures(ctx, &data.frames);
                        self.preview_delays =
                            data.frames.iter().map(|f| Duration::from_millis(f.delay_ms as u64)).collect();
                        self.preview_dims = data.frames.iter().map(|f| [f.w, f.h]).collect();
                        self.preview_info = data.info.clone();
                        self.preview_kind = data.kind;
                        self.preview_file_path = data.file_path.clone();
                        self.preview_duration = data.duration;
                        self.preview_frame_idx = 0;
                        self.preview_frame_at = Instant::now()
                            + self.preview_delays.first().copied().unwrap_or(Duration::from_millis(100));
                        self.preview_state = PreviewState::Ready;
                    }
                }
                Ok(PreviewEvent::Failed { key, message }) => {
                    let entry_encrypted = self
                        .preview_source_idx
                        .and_then(|i| self.entries.get(i))
                        .map(|e| e.encrypted)
                        .unwrap_or(false);
                    let kind = self
                        .archive_path
                        .as_deref()
                        .map(detect_kind)
                        .unwrap_or(ArchiveKind::Unknown);
                    let pw_failure = Self::looks_like_password_failure(
                        &message,
                        entry_encrypted,
                        self.any_encrypted(),
                        kind,
                    );
                    let dismissed =
                        self.preview_pw_dismissed_key.as_deref() == Some(key.as_str());
                    let prompt_for_password = pw_failure
                        && self.preview_attempt_used_empty
                        && !self.show_password_prompt
                        && !dismissed;
                    if prompt_for_password {
                        let name = self
                            .preview_source_idx
                            .and_then(|i| self.entries.get(i))
                            .map(|e| e.name.clone());
                        match name {
                            Some(name) => {
                                self.pending_pw_action =
                                    Some(PendingPasswordAction::Preview(name));
                                self.password_input.clear();
                                self.show_password_prompt = true;
                                self.status = "This file is password-protected — enter the password to preview it.".into();
                            }
                            None => {
                                self.preview_failed_keys.insert(key.clone());
                            }
                        }
                    } else {
                        // Password failures with no password tried are NOT
                        // hard failures: a later hover (after leaving and
                        // returning, or after entering a password) must be
                        // able to prompt/retry again.
                        if !(pw_failure && self.preview_attempt_used_empty) {
                            self.preview_failed_keys.insert(key.clone());
                        }
                        if pw_failure && !self.preview_attempt_used_empty {
                            self.status = "Preview failed: the password was incorrect. Re-enter it in the Password field, then hover the file again.".into();
                        }
                    }
                    if self.preview_entry.as_deref() == Some(key.as_str()) {
                        self.preview_state = PreviewState::Failed;
                        self.preview_info = if pw_failure {
                            "Password needed (or incorrect) for this file.".into()
                        } else {
                            message
                        };
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.preview_rx = None;
                    if self.preview_state == PreviewState::Loading {
                        self.preview_state = PreviewState::Idle;
                    }
                }
            }
        }
        // streaming video preview (ffmpeg rawvideo pipe, paced at 12 fps;
        // when paused we simply stop consuming, and the bounded channel
        // backpressure stalls ffmpeg's pipe writes)
        if self.video_frame_rx.is_some() && !self.video_paused {
            let now = Instant::now();
            if now >= self.video_next_at {
                let msg = self.video_frame_rx.as_ref().unwrap().try_recv();
                match msg {
                    Ok(VideoMsg::Frame(bytes)) => {
                        let [w, h] = self.video_dims;
                        let img = egui::ColorImage::from_rgba_unmultiplied(
                            [w as usize, h as usize],
                            &bytes,
                        );
                        if let Some(tex) = &mut self.video_texture {
                            tex.set(img, egui::TextureOptions::default());
                        } else {
                            self.video_texture = Some(ctx.load_texture(
                                "bwr-video",
                                img,
                                egui::TextureOptions::default(),
                            ));
                        }
                        self.video_frames_shown += 1;
                        self.video_next_at += Duration::from_millis(1000 / 30);
                        if self.video_next_at < now {
                            self.video_next_at = now + Duration::from_millis(1000 / 30);
                        }
                    }
                    Ok(VideoMsg::Ended) => {
                        self.video_frame_rx = None;
                        self.video_paused = false;
                        self.video_frames_shown = 0;
                    }
                    Err(mpsc::TryRecvError::Empty) => {
                        self.video_next_at = now + Duration::from_millis(20);
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.video_frame_rx = None;
                        self.video_paused = false;
                    }
                }
            }
        }
        // animated GIF frame advance
        if self.preview_state == PreviewState::Ready && self.preview_frames.len() > 1 {
            let now = Instant::now();
            if now >= self.preview_frame_at {
                self.preview_frame_idx = (self.preview_frame_idx + 1) % self.preview_frames.len();
                let d = self.preview_delays.get(self.preview_frame_idx).copied().unwrap_or(Duration::from_millis(100));
                self.preview_frame_at = now + d;
            }
        }
        // audio playback finished? (position reported by the audio worker)
        if self.audio_playing {
            let ended = match (self.audio_pos_cached, self.preview_duration) {
                (Some(pos), Some(dur)) => pos >= dur - 0.25,
                _ => false,
            };
            if ended {
                self.audio_playing = false;
                self.audio_has_sink = false;
            }
        }
    }

    // -- frame update -------------------------------------------------------------

    fn handle_dropped(&mut self, drops: Vec<PathBuf>) {
        if drops.is_empty() || self.job.is_some() {
            return;
        }
        if let Some(first_archive) = drops.iter().find(|p| is_archive_path(p)).cloned() {
            self.open_archive_job(first_archive, None);
        } else {
            self.open_create_dialog(drops, false);
        }
    }
}

#[derive(Clone, Copy)]
enum ToolbarIcon {
    Add,
    Extract,
    Test,
    View,
    Delete,
    Find,
    Wizard,
    Info,
}

fn draw_toolbar_icon(painter: &egui::Painter, r: egui::Rect, icon: ToolbarIcon, color: Color32) {
    let stroke = egui::Stroke::new(1.9_f32, color);
    let c = r.center();
    let p = egui::pos2;
    match icon {
        ToolbarIcon::Add => {
            painter.line_segment([p(r.left() + 3.0, c.y), p(r.right() - 3.0, c.y)], stroke);
            painter.line_segment([p(c.x, r.top() + 3.0), p(c.x, r.bottom() - 3.0)], stroke);
        }
        ToolbarIcon::Extract => {
            painter.line_segment([p(c.x, r.top() + 2.0), p(c.x, r.bottom() - 10.0)], stroke);
            painter.line_segment([p(c.x - 6.0, r.bottom() - 16.0), p(c.x, r.bottom() - 9.0)], stroke);
            painter.line_segment([p(c.x, r.bottom() - 9.0), p(c.x + 6.0, r.bottom() - 16.0)], stroke);
            painter.line_segment([p(r.left() + 3.0, r.bottom() - 4.0), p(r.right() - 3.0, r.bottom() - 4.0)], stroke);
            painter.line_segment([p(r.left() + 3.0, r.bottom() - 4.0), p(r.left() + 3.0, r.bottom() - 10.0)], stroke);
            painter.line_segment([p(r.right() - 3.0, r.bottom() - 4.0), p(r.right() - 3.0, r.bottom() - 10.0)], stroke);
        }
        ToolbarIcon::Test => {
            painter.add(egui::Shape::line(
                vec![p(r.left() + 3.0, c.y + 1.0), p(c.x - 3.0, r.bottom() - 6.0), p(r.right() - 3.0, r.top() + 5.0)],
                stroke,
            ));
        }
        ToolbarIcon::View => {
            painter.circle_stroke(c, 8.5_f32, stroke);
            painter.circle_filled(c, 2.8_f32, color);
            painter.line_segment([p(r.left() + 1.0, c.y), p(c.x - 9.0, c.y)], stroke);
            painter.line_segment([p(c.x + 9.0, c.y), p(r.right() - 1.0, c.y)], stroke);
        }
        ToolbarIcon::Delete => {
            painter.line_segment([p(r.left() + 5.0, r.top() + 5.0), p(r.right() - 5.0, r.bottom() - 5.0)], stroke);
            painter.line_segment([p(r.right() - 5.0, r.top() + 5.0), p(r.left() + 5.0, r.bottom() - 5.0)], stroke);
        }
        ToolbarIcon::Find => {
            painter.circle_stroke(p(c.x - 3.0, c.y - 3.0), 7.0_f32, stroke);
            painter.line_segment([p(c.x + 2.0, c.y + 2.0), p(r.right() - 3.0, r.bottom() - 3.0)], stroke);
        }
        ToolbarIcon::Wizard => {
            painter.line_segment([p(c.x, r.top() + 1.0), p(c.x, r.bottom() - 1.0)], stroke);
            painter.line_segment([p(r.left() + 1.0, c.y), p(r.right() - 1.0, c.y)], stroke);
            painter.line_segment([p(c.x - 6.0, c.y - 6.0), p(c.x + 6.0, c.y + 6.0)], stroke);
            painter.line_segment([p(c.x + 6.0, c.y - 6.0), p(c.x - 6.0, c.y + 6.0)], stroke);
        }
        ToolbarIcon::Info => {
            painter.circle_stroke(c, 9.5_f32, stroke);
            painter.circle_filled(p(c.x, c.y - 4.0), 1.7_f32, color);
            painter.line_segment([p(c.x, c.y - 1.0), p(c.x, c.y + 5.0)], stroke);
        }
    }
}

fn dim_color(c: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_premultiplied(c.r(), c.g(), c.b(), alpha)
}

fn shade_color(c: Color32, f: f32) -> Color32 {
    let s = |v: u8| ((v as f32 * f).clamp(0.0, 255.0)) as u8;
    Color32::from_rgb(s(c.r()), s(c.g()), s(c.b()))
}

fn icon_accent(icon: ToolbarIcon, enabled: bool, fallback: Color32) -> Color32 {
    if !enabled {
        return dim_color(fallback, 110);
    }
    match icon {
        ToolbarIcon::Add => Color32::from_rgb(80, 190, 110),
        ToolbarIcon::Test => Color32::from_rgb(80, 200, 120),
        ToolbarIcon::Delete => Color32::from_rgb(240, 100, 100),
        ToolbarIcon::Wizard => Color32::from_rgb(245, 180, 70),
        _ => Color32::from_rgb(100, 165, 255),
    }
}

/// Large full-width button used inside the hover preview (Play/Pause/Stop,
/// Play video): gradient body, hover brightening, easy click target.
fn preview_button(ui: &mut egui::Ui, label: &str, accent: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), 34.0),
        egui::Sense::click(),
    );
    let visuals = ui.visuals().clone();
    let base = if accent {
        visuals.selection.bg_fill
    } else {
        visuals.widgets.inactive.bg_fill
    };
    let fill = if resp.hovered() {
        shade_color(base, 1.28)
    } else {
        base
    };
    let painter = ui.painter();
    painter.rect_filled(rect, egui::Rounding::same(4.0), fill);
    painter.rect_filled(
        egui::Rect::from_min_size(rect.min, egui::vec2(rect.width(), rect.height() / 2.0)),
        egui::Rounding { nw: 4.0, ne: 4.0, sw: 0.0, se: 0.0 },
        shade_color(fill, 1.18),
    );
    painter.rect_stroke(
        rect.shrink(0.5),
        egui::Rounding::same(4.0),
        egui::Stroke::new(1.0_f32, shade_color(base, 0.65)),
    );
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(14.0),
        if accent { Color32::WHITE } else { visuals.text_color() },
    );
    resp.clicked()
}

/// WinRAR-style menu row: small icon in a gutter, label, right-aligned
/// shortcut, navy highlight on hover.
fn menu_item(
    ui: &mut egui::Ui,
    enabled: bool,
    icon: Option<ToolbarIcon>,
    label: &str,
    shortcut: &str,
) -> bool {
    let width = 252.0;
    let height = 24.0;
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(width, height),
        if enabled { egui::Sense::click() } else { egui::Sense::hover() },
    );
    let visuals = ui.visuals().clone();
    let hovered = enabled && response.hovered();
    let text_c = visuals.text_color();
    let fg = if !enabled {
        dim_color(text_c, 120)
    } else if hovered {
        Color32::WHITE
    } else {
        text_c
    };
    let weak = if hovered && enabled {
        Color32::WHITE
    } else if enabled {
        visuals.weak_text_color()
    } else {
        dim_color(text_c, 110)
    };
    let painter = ui.painter();
    if hovered {
        painter.rect_filled(
            rect.shrink(1.0),
            egui::Rounding::same(2.0),
            visuals.selection.bg_fill,
        );
    }
    if let Some(ic) = icon {
        let icon_c = if hovered {
            Color32::WHITE
        } else {
            icon_accent(ic, enabled, text_c)
        };
        draw_toolbar_icon(
            painter,
            egui::Rect::from_center_size(
                egui::pos2(rect.left() + 15.0, rect.center().y),
                egui::vec2(17.0, 16.0),
            ),
            ic,
            icon_c,
        );
    }
    painter.text(
        egui::pos2(rect.left() + 30.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(13.5),
        fg,
    );
    if !shortcut.is_empty() {
        painter.text(
            egui::pos2(rect.right() - 8.0, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            shortcut,
            egui::FontId::proportional(12.5),
            weak,
        );
    }
    enabled && response.clicked()
}

fn apply_theme(ctx: &egui::Context, mode: &str) {
    crate::theme::apply(ctx, mode);
}

// ---------------------------------------------------------------------------
// Self-update from GitHub Releases
// ---------------------------------------------------------------------------
// Checks the latest GitHub release (silent on startup, manual via
// Help > Check for updates / About). If newer: downloads the
// betterwinrar.exe asset, verifies its SHA-256 (release asset digest or
// SHA256SUMS.txt), then a detached PowerShell helper waits for this
// process to exit, replaces the running exe, and relaunches it with the
// original arguments. Overrides for testing/support:
// BETTERWINRAR_UPDATE_REPO=owner/repo, BETTERWINRAR_UPDATE_API=<full URL>.

const UPDATE_REPO_DEFAULT: &str = "soleki/BetterWinRAR";
const UPDATE_ASSET_NAME: &str = "betterwinrar.exe";
const UPDATE_SUMS_NAME: &str = "SHA256SUMS.txt";

#[derive(Debug, Clone)]
struct UpdateRelease {
    version: String,
    notes: String,
    exe_url: String,
    sha256: Option<String>,
    sums_url: Option<String>,
}

#[derive(Debug, Clone)]
enum UpdateState {
    Idle,
    Checking,
    UpToDate,
    Available(UpdateRelease),
    Downloading { done: u64, total: u64 },
    Failed(String),
}

enum UpdateMsg {
    Checked(Result<UpdateRelease, String>),
    DownloadProgress { done: u64, total: u64 },
    Downloaded(Result<PathBuf, String>),
}

fn update_repo_slug() -> String {
    std::env::var("BETTERWINRAR_UPDATE_REPO")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| UPDATE_REPO_DEFAULT.to_string())
}

fn parse_version(s: &str) -> Vec<u64> {
    s.trim()
        .trim_start_matches('v')
        .trim_start_matches('V')
        .split(|c: char| c == '.' || c == '-' || c == '_')
        .map(|seg| {
            let digits: String = seg.chars().take_while(|c| c.is_ascii_digit()).collect();
            digits.parse::<u64>().unwrap_or(0)
        })
        .collect()
}

fn version_is_newer(remote: &str, current: &str) -> bool {
    let a = parse_version(remote);
    let b = parse_version(current);
    let n = a.len().max(b.len());
    for i in 0..n {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        if x != y {
            return x > y;
        }
    }
    false
}

fn parse_sha256_sums(text: &str, filename: &str) -> Option<String> {
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        if name.eq_ignore_ascii_case(filename)
            && hash.len() == 64
            && hash.chars().all(|c| c.is_ascii_hexdigit())
        {
            return Some(hash.to_lowercase());
        }
    }
    None
}

fn parse_github_release(v: &serde_json::Value) -> Result<UpdateRelease, String> {
    let tag = v
        .get("tag_name")
        .and_then(|t| t.as_str())
        .ok_or_else(|| "Release response has no tag_name".to_string())?;
    let version = tag.trim().trim_start_matches('v').trim_start_matches('V').to_string();
    let notes = v
        .get("body")
        .and_then(|b| b.as_str())
        .unwrap_or_default()
        .trim()
        .to_string();
    let assets = v
        .get("assets")
        .and_then(|a| a.as_array())
        .ok_or_else(|| "Release response has no assets".to_string())?;
    let mut exe_url: Option<String> = None;
    let mut sha256: Option<String> = None;
    let mut sums_url: Option<String> = None;
    for a in assets {
        let name = a.get("name").and_then(|n| n.as_str()).unwrap_or_default();
        let url = a
            .get("browser_download_url")
            .and_then(|u| u.as_str())
            .unwrap_or_default()
            .to_string();
        if name.eq_ignore_ascii_case(UPDATE_ASSET_NAME) {
            exe_url = Some(url);
            if let Some(d) = a.get("digest").and_then(|d| d.as_str()) {
                if let Some(hex) = d.strip_prefix("sha256:") {
                    sha256 = Some(hex.to_lowercase());
                }
            }
        } else if name.eq_ignore_ascii_case(UPDATE_SUMS_NAME) {
            sums_url = Some(url);
        }
    }
    let exe_url = exe_url.ok_or_else(|| format!("Release {tag} has no {UPDATE_ASSET_NAME} asset"))?;
    Ok(UpdateRelease { version, notes, exe_url, sha256, sums_url })
}

fn fetch_latest_release() -> Result<UpdateRelease, String> {
    let api_override = std::env::var("BETTERWINRAR_UPDATE_API")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let url = api_override.clone().unwrap_or_else(|| {
        format!(
            "https://api.github.com/repos/{}/releases/latest",
            update_repo_slug()
        )
    });
    match fetch_via_api(&url) {
        Ok(r) => Ok(r),
        Err(api_err) => {
            // The unauthenticated API is rate-limited per IP (60/hr); the
            // releases Atom feed on github.com is not. Fall back to it
            // (except when a test override API URL is in use).
            if api_override.is_some() {
                Err(api_err)
            } else {
                fetch_via_atom()
                    .map_err(|e| format!("{api_err}; fallback check also failed: {e}"))
            }
        }
    }
}

fn fetch_via_api(url: &str) -> Result<UpdateRelease, String> {
    let resp = ureq::get(url)
        .set("User-Agent", "BetterWinRAR updater")
        .set("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| format!("Update check failed: {e}"))?;
    let text = resp
        .into_string()
        .map_err(|e| format!("Update check failed: {e}"))?;
    let v: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("Bad update response: {e}"))?;
    parse_github_release(&v)
}

fn fetch_via_atom() -> Result<UpdateRelease, String> {
    let repo = update_repo_slug();
    let url = format!("https://github.com/{repo}/releases.atom");
    let resp = ureq::get(&url)
        .set("User-Agent", "BetterWinRAR updater")
        .call()
        .map_err(|e| format!("Update check failed: {e}"))?;
    let text = resp
        .into_string()
        .map_err(|e| format!("Update check failed: {e}"))?;
    parse_atom_latest(&text, &repo)
}

/// Parse the first entry of a GitHub releases Atom feed into a release
/// (asset URLs follow our fixed naming convention; checksum comes from
/// SHA256SUMS.txt at download time).
fn parse_atom_latest(text: &str, repo: &str) -> Result<UpdateRelease, String> {
    let entry = text
        .split("<entry>")
        .nth(1)
        .ok_or_else(|| "Atom feed has no entries".to_string())?;
    let tag = entry
        .split("/tag/")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .filter(|t| !t.is_empty())
        .ok_or_else(|| "Atom entry has no release tag".to_string())?;
    let version = tag.trim_start_matches('v').trim_start_matches('V').to_string();
    let notes = entry
        .split("<content")
        .nth(1)
        .and_then(|rest| rest.split('>').nth(1))
        .and_then(|rest| rest.split("</content>").next())
        .map(|html_esc| {
            let unescaped = html_esc
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&quot;", "\"")
                .replace("&#39;", "'")
                .replace("&apos;", "'")
                .replace("&amp;", "&");
            // strip tags, collapse whitespace
            let mut plain = String::with_capacity(unescaped.len());
            let mut in_tag = false;
            for ch in unescaped.chars() {
                match ch {
                    '<' => in_tag = true,
                    '>' => in_tag = false,
                    _ if !in_tag => plain.push(ch),
                    _ => {}
                }
            }
            plain
                .lines()
                .map(|l| l.trim())
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    Ok(UpdateRelease {
        version,
        notes,
        exe_url: format!(
            "https://github.com/{repo}/releases/download/{tag}/{UPDATE_ASSET_NAME}"
        ),
        sha256: None,
        sums_url: Some(format!(
            "https://github.com/{repo}/releases/download/{tag}/{UPDATE_SUMS_NAME}"
        )),
    })
}

fn download_update_file(
    tx: &mpsc::Sender<UpdateMsg>,
    rel: &UpdateRelease,
) -> Result<PathBuf, String> {
    use std::io::{Read as _, Write as _};
    // Expected checksum: asset digest, else SHA256SUMS.txt, else unverified.
    let mut expected = rel.sha256.clone();
    if expected.is_none() {
        if let Some(sums_url) = &rel.sums_url {
            if let Ok(resp) = ureq::get(sums_url)
                .set("User-Agent", "BetterWinRAR updater")
                .call()
            {
                if let Ok(text) = resp.into_string() {
                    expected = parse_sha256_sums(&text, UPDATE_ASSET_NAME);
                }
            }
        }
    }
    let dir = temp_root().join("betterwinrar-update");
    std::fs::create_dir_all(&dir).map_err(|e| format!("Cannot create update folder: {e}"))?;
    let dest = dir.join("betterwinrar-download.exe");
    let _ = std::fs::remove_file(&dest);
    let resp = ureq::get(&rel.exe_url)
        .set("User-Agent", "BetterWinRAR updater")
        .call()
        .map_err(|e| format!("Download failed: {e}"))?;
    let total: u64 = resp
        .header("Content-Length")
        .and_then(|h| h.parse().ok())
        .unwrap_or(0);
    let mut reader = resp.into_reader();
    let mut file =
        std::fs::File::create(&dest).map_err(|e| format!("Cannot create download file: {e}"))?;
    let mut buf = [0u8; 64 * 1024];
    let mut done: u64 = 0;
    let mut last_sent = 0u64;
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("Download failed: {e}"))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])
            .map_err(|e| format!("Cannot write download: {e}"))?;
        done += n as u64;
        if done - last_sent >= 256 * 1024 || (total > 0 && done >= total) {
            last_sent = done;
            let _ = tx.send(UpdateMsg::DownloadProgress { done, total });
        }
    }
    file.flush().ok();
    drop(file);
    if let Some(exp) = &expected {
        let hashes = hash_file(&dest).map_err(|e| format!("Cannot verify download: {e}"))?;
        if !hashes.sha256.eq_ignore_ascii_case(exp) {
            let _ = std::fs::remove_file(&dest);
            return Err(format!(
                "Downloaded file failed its SHA-256 check (expected {exp}, got {}). Nothing was installed.",
                hashes.sha256
            ));
        }
    }
    Ok(dest)
}

fn fmt_eta(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return String::new();
    }
    let s = secs as u64;
    if s < 60 {
        format!("{s}s left")
    } else {
        format!("{}m {:02}s left", s / 60, s % 60)
    }
}

struct TreeNode {
    component: String,
    path: String,
    is_dir: bool,
    entry_idx: Option<usize>,
    children: Vec<usize>,
    agg_size: u64,
    agg_packed: u64,
}

#[derive(Clone)]
struct TreeRow {
    entry_idx: Option<usize>,
    path: String, // full path for dir rows; empty for files
    depth: usize,
    is_dir: bool,
    has_children: bool,
    collapsed: bool,
    agg_size: u64,
    agg_packed: u64,
}

#[derive(Clone)]
struct DecodedFrame {
    w: u32,
    h: u32,
    bytes: Vec<u8>,
    delay_ms: u32,
}

enum VideoMsg {
    Frame(Vec<u8>),
    Ended,
}

struct PipeAudioSource {
    rx: mpsc::Receiver<Vec<i16>>,
    buf: std::collections::VecDeque<i16>,
}

impl Iterator for PipeAudioSource {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        loop {
            if let Some(s) = self.buf.pop_front() {
                return Some(s as f32 / 32768.0);
            }
            match self.rx.recv() {
                Ok(chunk) => self.buf.extend(chunk.into_iter()),
                Err(_) => return None,
            }
        }
    }
}

impl rodio::Source for PipeAudioSource {
    fn current_frame_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> u16 {
        2
    }
    fn sample_rate(&self) -> u32 {
        48000
    }
    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

enum AudioCmd {
    PlayForVideo { rx: mpsc::Receiver<Vec<i16>>, muted: bool },
    SetVolume(f32),
    Play(PathBuf),
    Pause,
    Resume,
    Stop,
}

enum AudioState {
    Started,
    Paused,
    Stopped,
    Position(f64),
    ExternalPlaying,
    Error(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PreviewKind {
    Image,
    Audio,
    Video,
}

#[derive(Clone)]
struct PreviewData {
    frames: Vec<DecodedFrame>,
    info: String,
    kind: PreviewKind,
    file_path: Option<PathBuf>,
    duration: Option<f64>,
}

enum PreviewEvent {
    Ready {
        key: String,
        data: PreviewData,
    },
    Failed {
        key: String,
        message: String,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PreviewState {
    Idle,
    Loading,
    Ready,
    Failed,
}

fn preview_kind_of(name: &str) -> Option<PreviewKind> {
    let lower = name.to_lowercase();
    if [".png", ".jpg", ".jpeg", ".gif", ".bmp", ".webp", ".tif", ".tiff", ".ico"]
        .iter()
        .any(|ext| lower.ends_with(ext))
    {
        Some(PreviewKind::Image)
    } else if [
        ".mp3", ".wav", ".wave", ".ogg", ".oga", ".flac", ".m4a", ".aac", ".opus", ".wma",
        ".aif", ".aiff",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
    {
        Some(PreviewKind::Audio)
    } else if [
        ".mp4", ".m4v", ".mkv", ".avi", ".mov", ".webm", ".wmv", ".flv", ".ts", ".mts",
        ".m2ts", ".3gp", ".mpg", ".mpeg", ".ogv", ".asf",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
    {
        Some(PreviewKind::Video)
    } else {
        None
    }
}

fn fmt_duration_clock(secs: f64) -> String {
    let s = secs.max(0.0).round() as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

fn probe_video_dims(path: &Path) -> Option<(u32, u32)> {
    if let Some(probe) = find_media_tool("ffprobe") {
        let mut cmd = std::process::Command::new(&probe);
        cmd.args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=width,height", "-of", "csv=p=0"])
            .arg(path);
        hide_child_console(&mut cmd);
        if let Ok(out) = cmd.output() {
            let txt = String::from_utf8_lossy(&out.stdout);
            let parts: Vec<&str> = txt.trim().split(',').collect();
            if parts.len() >= 2 {
                let w: u32 = parts[0].trim().parse().unwrap_or(0);
                let h: u32 = parts[1].trim().parse().unwrap_or(0);
                if w > 0 && h > 0 {
                    return Some((w, h));
                }
            }
        }
    }
    // No ffprobe: ask Media Foundation (Windows built-in codecs).
    #[cfg(windows)]
    {
        if let Some(info) = mf_probe(path) {
            if info.width > 0 && info.height > 0 {
                return Some((info.width, info.height));
            }
        }
    }
    None
}

fn probe_audio_duration(path: &Path) -> Option<f64> {
    // ffprobe first (accurate), rodio estimate as fallback
    if let Some(probe) = find_media_tool("ffprobe") {
        let mut cmd = std::process::Command::new(&probe);
        cmd.args(["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0"])
            .arg(path);
        hide_child_console(&mut cmd);
        if let Ok(out) = cmd.output() {
            if let Ok(txt) = String::from_utf8(out.stdout) {
                if let Ok(d) = txt.trim().parse::<f64>() {
                    return Some(d);
                }
            }
        }
    }
    use rodio::Source as _;
    // rodio's ISOMP4 adapter can panic during init on some M4A files
    let rodio_dur = (|| -> Option<f64> {
        let file = std::fs::File::open(path).ok()?;
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            rodio::Decoder::new(std::io::BufReader::new(file))
        }));
        let decoder = caught.ok()?.ok()?;
        decoder.total_duration().map(|d| d.as_secs_f64())
    })();
    if rodio_dur.is_some() {
        return rodio_dur;
    }
    // Last resort (also covers M4A where rodio fails): Media Foundation.
    #[cfg(windows)]
    {
        if let Some(info) = mf_probe(path) {
            return info.duration_secs;
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Native Media Foundation decoding (Windows built-in codecs)
// ---------------------------------------------------------------------------
// When ffmpeg/ffprobe are not installed, media previews still work for the
// common containers/codecs that ship with Windows (H.264 MP4/MOV, WMV/WMA,
// MP3, AAC/M4A, and AVI with standard codecs) via IMFSourceReader. FFmpeg,
// when present, remains preferred for exotic formats (MKV/VP9/FLV/...).

#[cfg(windows)]
use windows::Win32::Media::MediaFoundation as MF;

#[cfg(windows)]
struct MfGuard {
    uninit_com: bool,
}

#[cfg(windows)]
impl MfGuard {
    fn new() -> Option<Self> {
        use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
        let hr = unsafe { CoInitializeEx(std::ptr::null_mut(), COINIT_APARTMENTTHREADED as u32) };
        let uninit_com = hr >= 0;
        match unsafe { MF::MFStartup(MF::MF_VERSION, MF::MFSTARTUP_FULL) } {
            Ok(()) => Some(Self { uninit_com }),
            Err(_) => {
                if uninit_com {
                    unsafe { windows_sys::Win32::System::Com::CoUninitialize() };
                }
                None
            }
        }
    }
}

#[cfg(windows)]
impl Drop for MfGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = MF::MFShutdown();
            if self.uninit_com {
                windows_sys::Win32::System::Com::CoUninitialize();
            }
        }
    }
}

#[cfg(windows)]
#[allow(dead_code)]
struct MfInfo {
    width: u32,
    height: u32,
    duration_secs: Option<f64>,
    has_audio: bool,
}

#[cfg(windows)]
fn mf_create_reader(path: &Path) -> Option<MF::IMFSourceReader> {
    let url = windows::core::HSTRING::from(path.as_os_str());
    unsafe { MF::MFCreateSourceReaderFromURL(&url, None::<&MF::IMFAttributes>).ok() }
}

#[cfg(windows)]
fn mf_first_video_stream() -> u32 {
    MF::MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32
}

#[cfg(windows)]
fn mf_first_audio_stream() -> u32 {
    MF::MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32
}

#[cfg(windows)]
fn mf_mt_frame_size(mt: &MF::IMFMediaType) -> Option<(u32, u32)> {
    let v = unsafe { mt.GetUINT64(&MF::MF_MT_FRAME_SIZE).ok()? };
    Some(((v >> 32) as u32, (v & 0xffff_ffff) as u32))
}

#[cfg(windows)]
fn mf_mt_guid(mt: &MF::IMFMediaType, key: &windows::core::GUID) -> Option<windows::core::GUID> {
    unsafe { mt.GetGUID(key).ok() }
}

#[cfg(windows)]
fn mf_mt_u32(mt: &MF::IMFMediaType, key: &windows::core::GUID) -> Option<u32> {
    unsafe { mt.GetUINT32(key).ok() }
}

#[cfg(windows)]
fn mf_probe(path: &Path) -> Option<MfInfo> {
    let _guard = MfGuard::new()?;
    let reader = mf_create_reader(path)?;
    // duration (100-ns units) from the media source presentation attribute
    let duration_secs = (|| {
        let pv = unsafe {
            reader.GetPresentationAttribute(
                MF::MF_SOURCE_READER_MEDIASOURCE.0 as u32,
                &MF::MF_PD_DURATION,
            )
        }
        .ok()?;
        let units = u64::try_from(&pv).ok()?;
        Some(units as f64 / 10_000_000.0)
    })();
    let (width, height) = mf_first_video_dims(&reader).unwrap_or((0, 0));
    let has_audio = unsafe { reader.GetCurrentMediaType(mf_first_audio_stream()) }.is_ok()
        || unsafe { reader.GetNativeMediaType(mf_first_audio_stream(), 0) }.is_ok();
    Some(MfInfo { width, height, duration_secs, has_audio })
}

#[cfg(windows)]
fn mf_first_video_dims(reader: &MF::IMFSourceReader) -> Option<(u32, u32)> {
    if let Ok(mt) = unsafe { reader.GetCurrentMediaType(mf_first_video_stream()) } {
        if let Some(d) = mf_mt_frame_size(&mt) {
            if d.0 > 0 && d.1 > 0 {
                return Some(d);
            }
        }
    }
    if let Ok(mt) = unsafe { reader.GetNativeMediaType(mf_first_video_stream(), 0) } {
        return mf_mt_frame_size(&mt);
    }
    None
}

#[cfg(windows)]
fn mf_seek(reader: &MF::IMFSourceReader, secs: f64, stream: u32) {
    // Some sources ignore SetCurrentPosition on a fresh reader that has not
    // delivered a sample yet; prime it with one read first.
    let _ = mf_read_sample(reader, stream);
    let pos = windows::core::PROPVARIANT::from((secs * 10_000_000.0) as i64);
    let null_guid = windows::core::GUID::zeroed();
    let res = unsafe { reader.SetCurrentPosition(&null_guid, &pos) };
    ole_log(&format!("MF SetCurrentPosition({secs}s) -> {res:?}"));
    if res.is_ok() {
        let _ = unsafe { reader.Flush(MF::MF_SOURCE_READER_ALL_STREAMS.0 as u32) };
    }
}

/// Returns (sample, stream flags, timestamp in 100-ns units); None at EOF/error.
#[cfg(windows)]
fn mf_read_sample(
    reader: &MF::IMFSourceReader,
    stream: u32,
) -> Option<(MF::IMFSample, u32, i64)> {
    let mut sample: Option<MF::IMFSample> = None;
    let mut flags: u32 = 0;
    let mut ts: i64 = 0;
    let mut actual: u32 = 0;
    let res = unsafe {
        reader.ReadSample(
            stream,
            0,
            Some(&mut actual),
            Some(&mut flags),
            Some(&mut ts),
            Some(&mut sample),
        )
    };
    if res.is_err() {
        return None;
    }
    let sample = sample?;
    if ts == 0 {
        if let Ok(t) = unsafe { sample.GetSampleTime() } {
            ts = t;
        }
    }
    Some((sample, flags, ts))
}

#[cfg(windows)]
fn mf_sample_bytes(sample: &MF::IMFSample) -> Option<Vec<u8>> {
    let buf = unsafe { sample.ConvertToContiguousBuffer().ok()? };
    let mut ptr: *mut u8 = std::ptr::null_mut();
    let mut maxlen: u32 = 0;
    let mut curlen: u32 = 0;
    unsafe {
        buf.Lock(&mut ptr, Some(&mut maxlen), Some(&mut curlen)).ok()?;
    }
    let mut out = Vec::new();
    if !ptr.is_null() && curlen > 0 {
        out = unsafe { std::slice::from_raw_parts(ptr, curlen as usize) }.to_vec();
    }
    unsafe {
        let _ = buf.Unlock();
    }
    Some(out)
}

/// Like mf_sample_bytes, but also reports the 2D pitch (row stride, possibly
/// negative for bottom-up frames) when the buffer exposes IMF2DBuffer.
#[cfg(windows)]
fn mf_sample_bytes2(sample: &MF::IMFSample) -> Option<(Vec<u8>, Option<i32>)> {
    use windows::core::Interface as _;
    let buf = unsafe { sample.ConvertToContiguousBuffer().ok()? };
    if let Ok(b2d) = buf.cast::<MF::IMF2DBuffer>() {
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut pitch: i32 = 0;
        if unsafe { b2d.Lock2D(&mut ptr, &mut pitch) }.is_ok() {
            let len = unsafe { buf.GetCurrentLength().unwrap_or(0) } as usize;
            let mut out = Vec::new();
            if !ptr.is_null() && len > 0 {
                out = unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec();
            }
            unsafe {
                let _ = b2d.Unlock2D();
            }
            if !out.is_empty() && pitch != 0 {
                return Some((out, Some(pitch)));
            }
        }
    }
    mf_sample_bytes(sample).map(|b| (b, None))
}

#[cfg(windows)]
fn mf_yuv_to_rgb(y: u8, u: u8, v: u8) -> (u8, u8, u8) {
    // BT.601 limited range
    let yv = 1.164 * (y as f32 - 16.0);
    let du = u as f32 - 128.0;
    let dv = v as f32 - 128.0;
    let cl = |x: f32| x.clamp(0.0, 255.0) as u8;
    (cl(yv + 1.596 * dv), cl(yv - 0.813 * dv - 0.391 * du), cl(yv + 2.018 * du))
}

/// Convert one decoded MF video frame to packed RGBA at (dst_w, dst_h) with
/// nearest-neighbour scaling. Handles the common MF subtypes; stride may be
/// negative for bottom-up RGB frames.
#[cfg(windows)]
fn mf_frame_to_rgba(
    src: &[u8],
    subtype: &windows::core::GUID,
    src_w: u32,
    src_h: u32,
    stride: i32,
    dst_w: u32,
    dst_h: u32,
) -> Option<Vec<u8>> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return None;
    }
    let get = |i: usize| -> Option<u8> { src.get(i).copied() };
    let mut out = vec![0u8; (dst_w * dst_h * 4) as usize];
    let bottom_up = stride < 0;
    let row_bytes = stride.unsigned_abs() as usize;
    let is_rgb32 = *subtype == MF::MFVideoFormat_RGB32;
    let is_rgb24 = *subtype == MF::MFVideoFormat_RGB24;
    let is_nv12 = *subtype == MF::MFVideoFormat_NV12;
    let is_iyuv = *subtype == MF::MFVideoFormat_IYUV;
    let is_yv12 = *subtype == MF::MFVideoFormat_YV12;
    let is_yuy2 = *subtype == MF::MFVideoFormat_YUY2;
    let is_uyvy = *subtype == MF::MFVideoFormat_UYVY;
    if !(is_rgb32 || is_rgb24 || is_nv12 || is_iyuv || is_yv12 || is_yuy2 || is_uyvy) {
        return None;
    }
    let uv_plane_off = row_bytes * src_h as usize;
    for dy in 0..dst_h {
        let sy = ((dy as u64 * src_h as u64) / dst_h as u64) as usize;
        let src_row = if bottom_up && (is_rgb32 || is_rgb24) {
            (src_h as usize - 1).saturating_sub(sy)
        } else {
            sy
        };
        for dx in 0..dst_w {
            let sx = ((dx as u64 * src_w as u64) / dst_w as u64) as usize;
            let rgb: (u8, u8, u8) = if is_rgb32 {
                let i = src_row * row_bytes + sx * 4;
                (get(i + 2)?, get(i + 1)?, get(i)?)
            } else if is_rgb24 {
                let i = src_row * row_bytes + sx * 3;
                (get(i + 2)?, get(i + 1)?, get(i)?)
            } else if is_nv12 {
                let y = get(sy * row_bytes + sx)?;
                let uv = uv_plane_off + (sy / 2) * row_bytes + (sx / 2) * 2;
                mf_yuv_to_rgb(y, get(uv)?, get(uv + 1)?)
            } else if is_iyuv || is_yv12 {
                let y = get(sy * row_bytes + sx)?;
                let half = row_bytes / 2;
                let (u_off, v_off) = if is_iyuv {
                    (uv_plane_off, uv_plane_off + half * (src_h as usize / 2))
                } else {
                    (uv_plane_off + half * (src_h as usize / 2), uv_plane_off)
                };
                let u = get(u_off + (sy / 2) * half + sx / 2)?;
                let v = get(v_off + (sy / 2) * half + sx / 2)?;
                mf_yuv_to_rgb(y, u, v)
            } else if is_yuy2 {
                let pair = sy * row_bytes + (sx / 2) * 4;
                let y = get(pair + if sx % 2 == 0 { 0 } else { 2 })?;
                mf_yuv_to_rgb(y, get(pair + 1)?, get(pair + 3)?)
            } else {
                // UYVY
                let pair = sy * row_bytes + (sx / 2) * 4;
                let y = get(pair + if sx % 2 == 0 { 1 } else { 3 })?;
                mf_yuv_to_rgb(y, get(pair)?, get(pair + 2)?)
            };
            let o = ((dy * dst_w + dx) * 4) as usize;
            out[o] = rgb.0;
            out[o + 1] = rgb.1;
            out[o + 2] = rgb.2;
            out[o + 3] = 255;
        }
    }
    Some(out)
}

#[cfg(windows)]
struct MfVideoFmt {
    subtype: windows::core::GUID,
    width: u32,
    height: u32,
    stride: i32,
}

#[cfg(windows)]
fn mf_default_stride(subtype: &windows::core::GUID, w: u32) -> i32 {
    let w = w as i32;
    if *subtype == MF::MFVideoFormat_RGB32 {
        w * 4
    } else if *subtype == MF::MFVideoFormat_RGB24 {
        w * 3
    } else if *subtype == MF::MFVideoFormat_YUY2 || *subtype == MF::MFVideoFormat_UYVY {
        w * 2
    } else {
        // NV12 / planar YUV luma stride
        w
    }
}

#[cfg(windows)]
fn mf_configure_video(
    reader: &MF::IMFSourceReader,
    dst_w: u32,
    dst_h: u32,
) -> Option<MfVideoFmt> {
    let _ = (dst_w, dst_h); // scaling is done in mf_frame_to_rgba
    let stream = mf_first_video_stream();
    let supported = |sub: &windows::core::GUID| {
        *sub == MF::MFVideoFormat_RGB32
            || *sub == MF::MFVideoFormat_NV12
            || *sub == MF::MFVideoFormat_RGB24
            || *sub == MF::MFVideoFormat_IYUV
            || *sub == MF::MFVideoFormat_YV12
            || *sub == MF::MFVideoFormat_YUY2
            || *sub == MF::MFVideoFormat_UYVY
    };
    let fmt_from_type = |mt: &MF::IMFMediaType| -> Option<MfVideoFmt> {
        let sub = mf_mt_guid(mt, &MF::MF_MT_SUBTYPE)?;
        if !supported(&sub) {
            return None;
        }
        let (w, h) = mf_mt_frame_size(mt)?;
        let stride = mf_mt_u32(mt, &MF::MF_MT_DEFAULT_STRIDE)
            .map(|v| v as i32)
            .filter(|s| *s != 0)
            .unwrap_or_else(|| mf_default_stride(&sub, w));
        Some(MfVideoFmt { subtype: sub, width: w, height: h, stride })
    };
    // Ask the decoder for an uncompressed output format. GetNativeMediaType
    // only enumerates the compressed demuxer types, and a bare hand-built
    // type is rejected (MF_E_INVALIDMEDIATYPE): the accepted recipe is to
    // clone the native type's attributes (frame rate, pixel aspect, ...)
    // and change only the subtype (and uncompressed-format flags).
    if let Ok(base) = unsafe { reader.GetCurrentMediaType(stream) } {
        if let Some((nw, nh)) = mf_mt_frame_size(&base) {
            let frame_rate = unsafe { base.GetUINT64(&MF::MF_MT_FRAME_RATE).ok() };
            let pixel_aspect = unsafe { base.GetUINT64(&MF::MF_MT_PIXEL_ASPECT_RATIO).ok() }
                .unwrap_or((1u64 << 32) | 1);
            // First try scaled output at the preview size (the SourceReader's
            // video processor then scales during decode - much cheaper for
            // large sources than scaling full-res frames here). Then native
            // size in decoder-friendly formats.
            let mut attempts: Vec<(windows::core::GUID, u32, u32, bool)> = Vec::new();
            if dst_w > 0 && dst_h > 0 && (dst_w != nw || dst_h != nh) {
                attempts.push((MF::MFVideoFormat_NV12, dst_w, dst_h, true));
                attempts.push((MF::MFVideoFormat_RGB32, dst_w, dst_h, true));
            }
            for sub in [
                MF::MFVideoFormat_NV12,
                MF::MFVideoFormat_RGB32,
                MF::MFVideoFormat_YUY2,
                MF::MFVideoFormat_UYVY,
                MF::MFVideoFormat_IYUV,
                MF::MFVideoFormat_YV12,
                MF::MFVideoFormat_RGB24,
            ] {
                attempts.push((sub, nw, nh, false));
            }
            for (sub, want_w, want_h, exact_size) in attempts {
                let Ok(mt) = (unsafe { MF::MFCreateMediaType() }) else { continue };
                let stride = mf_default_stride(&sub, want_w);
                let planar = sub == MF::MFVideoFormat_NV12
                    || sub == MF::MFVideoFormat_IYUV
                    || sub == MF::MFVideoFormat_YV12;
                let sample_size = (stride.unsigned_abs() as u64)
                    .saturating_mul(want_h as u64)
                    .saturating_mul(if planar { 3 } else { 1 })
                    / if planar { 2 } else { 1 };
                unsafe {
                    let _ = mt.SetGUID(&MF::MF_MT_MAJOR_TYPE, &MF::MFMediaType_Video);
                    let _ = mt.SetGUID(&MF::MF_MT_SUBTYPE, &sub);
                    let _ = mt.SetUINT64(&MF::MF_MT_FRAME_SIZE, ((want_w as u64) << 32) | want_h as u64);
                    if let Some(fr) = frame_rate {
                        let _ = mt.SetUINT64(&MF::MF_MT_FRAME_RATE, fr);
                    }
                    let _ = mt.SetUINT64(&MF::MF_MT_PIXEL_ASPECT_RATIO, pixel_aspect);
                    let _ = mt.SetUINT32(&MF::MF_MT_ALL_SAMPLES_INDEPENDENT, 1);
                    let _ = mt.SetUINT32(&MF::MF_MT_FIXED_SIZE_SAMPLES, 1);
                    let _ = mt.SetUINT32(&MF::MF_MT_SAMPLE_SIZE, sample_size as u32);
                    let _ = mt.SetUINT32(&MF::MF_MT_DEFAULT_STRIDE, stride as u32);
                }
                let set_res = unsafe { reader.SetCurrentMediaType(stream, None, &mt) };
                ole_log(&format!(
                    "MF SetCurrentMediaType({sub:?} {want_w}x{want_h} exact={exact_size}) -> {set_res:?}"
                ));
                if set_res.is_ok() {
                    if let Ok(cur) = unsafe { reader.GetCurrentMediaType(stream) } {
                        if let Some(fmt) = fmt_from_type(&cur) {
                            if fmt.subtype == sub
                                && (!exact_size || (fmt.width == want_w && fmt.height == want_h))
                            {
                                return Some(fmt);
                            }
                        }
                    }
                }
            }
        }
    }
    // Fallback: whatever the current type is, if we can convert it.
    let cur = unsafe { reader.GetCurrentMediaType(stream).ok()? };
    let subtype = mf_mt_guid(&cur, &MF::MF_MT_SUBTYPE)?;
    ole_log(&format!(
        "MF configure fallback subtype={subtype:?} size={:?}",
        mf_mt_frame_size(&cur)
    ));
    fmt_from_type(&cur)
}

/// One RGBA frame near `at_secs` (scaled to <=640px), for the hover thumbnail.
#[cfg(windows)]
fn mf_extract_frame(path: &Path, at_secs: f64) -> Option<(Vec<u8>, u32, u32)> {
    let _guard = MfGuard::new()?;
    let reader = mf_create_reader(path)?;
    let (nw, nh) = mf_first_video_dims(&reader)?;
    let (dw0, dh0) = downscale_dims(nw, nh, 640);
    let (dw, dh) = ((dw0 - dw0 % 2).max(2), (dh0 - dh0 % 2).max(2));
    let fmt = mf_configure_video(&reader, dw, dh)?;
    if at_secs > 0.05 {
        mf_seek(&reader, at_secs, mf_first_video_stream());
    }
    ole_log(&format!(
        "MF extract fmt subtype={:?} {}x{} stride={} -> {}x{} at {at_secs}s",
        fmt.subtype,
        fmt.width,
        fmt.height,
        fmt.stride,
        dw,
        dh
    ));
    let stream = mf_first_video_stream();
    let mut dropped = 0u32;
    for i in 0..600 {
        let Some((sample, flags, ts)) = mf_read_sample(&reader, stream) else {
            ole_log(&format!("MF extract read {i}: no sample (EOF/error)"));
            break;
        };
        if i < 3 || dropped > 0 {
            ole_log(&format!("MF extract read {i}: flags=0x{flags:X} ts={ts}"));
        }
        if flags & MF::MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            break;
        }
        let ts_secs = ts as f64 / 10_000_000.0;
        if at_secs > 0.05 && ts_secs + 0.001 < at_secs && dropped < 300 {
            dropped += 1;
            continue;
        }
        let Some((bytes, pitch)) = mf_sample_bytes2(&sample) else {
            ole_log("MF extract: sample bytes None");
            break;
        };
        ole_log(&format!("MF extract sample bytes len={} pitch={pitch:?}", bytes.len()));
        let stride = pitch.unwrap_or(fmt.stride);
        let Some(rgba) = mf_frame_to_rgba(&bytes, &fmt.subtype, fmt.width, fmt.height, stride, dw, dh) else {
            ole_log("MF extract: frame conversion unsupported");
            break;
        };
        return Some((rgba, dw, dh));
    }
    None
}

/// Streaming video thread body (MF): decodes with the OS codecs and sends
/// RGBA frames at the preview size. Mirrors the ffmpeg pipe thread: the
/// bounded channel provides backpressure (pause) and disconnect ends it.
#[cfg(windows)]
fn mf_stream_video(
    path: &Path,
    offset_secs: f64,
    dst_w: u32,
    dst_h: u32,
    tx: &mpsc::SyncSender<VideoMsg>,
) {
    let Some(_guard) = MfGuard::new() else {
        let _ = tx.send(VideoMsg::Ended);
        return;
    };
    let Some(reader) = mf_create_reader(path) else {
        let _ = tx.send(VideoMsg::Ended);
        return;
    };
    let Some(fmt) = mf_configure_video(&reader, dst_w, dst_h) else {
        let _ = tx.send(VideoMsg::Ended);
        return;
    };
    if offset_secs > 0.05 {
        mf_seek(&reader, offset_secs, mf_first_video_stream());
    }
    ole_log(&format!(
        "MF stream start offset={offset_secs} fmt={:?} {}x{}",
        fmt.subtype, fmt.width, fmt.height
    ));
    let stream = mf_first_video_stream();
    let mut dropped = 0u32;
    let mut sent = 0u32;
    let mut first_ts: Option<i64> = None;
    let mut last_frame: Option<Vec<u8>> = None;
    let mut next_slot: f64 = 0.0;
    loop {
        let Some((sample, flags, ts)) = mf_read_sample(&reader, stream) else {
            ole_log(&format!("MF stream ended: no sample (sent={sent} dropped={dropped} first_ts={first_ts:?})"));
            break;
        };
        if first_ts.is_none() {
            first_ts = Some(ts);
            ole_log(&format!("MF stream first sample ts={ts} flags=0x{flags:X}"));
        }
        if flags & MF::MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            ole_log(&format!("MF stream ended: EOS flag (sent={sent} dropped={dropped})"));
            break;
        }
        let ts_secs = ts as f64 / 10_000_000.0;
        if offset_secs > 0.05 && ts_secs + 0.001 < offset_secs && dropped < 5000 {
            dropped += 1;
            continue;
        }
        let Some((bytes, pitch)) = mf_sample_bytes2(&sample) else { continue };
        let stride = pitch.unwrap_or(fmt.stride);
        let Some(rgba) = mf_frame_to_rgba(
            &bytes, &fmt.subtype, fmt.width, fmt.height, stride, dst_w, dst_h,
        ) else {
            ole_log(&format!("MF stream ended: conversion unsupported (sent={sent} dropped={dropped})"));
            break;
        };
        // Resample to 30 fps (like ffmpeg's fps=30 filter): the UI paces
        // consumption at a fixed 30 fps, so low-fps sources must be
        // duplicated and high-fps sources dropped to play in real time.
        let step = 1.0f64 / 30.0;
        let send_frame = |tx: &mpsc::SyncSender<VideoMsg>, f: Vec<u8>, sent: &mut u32| -> bool {
            if tx.send(VideoMsg::Frame(f)).is_err() {
                return false;
            }
            *sent += 1;
            true
        };
        if last_frame.is_none() {
            if !send_frame(tx, rgba.clone(), &mut sent) {
                ole_log("MF stream ended: receiver dropped");
                return;
            }
            next_slot = ts_secs + step;
            last_frame = Some(rgba);
            continue;
        }
        let prev = last_frame.clone().unwrap();
        let mut alive = true;
        while next_slot < ts_secs - 0.001 {
            if !send_frame(tx, prev.clone(), &mut sent) {
                alive = false;
                break;
            }
            next_slot += step;
        }
        if !alive {
            ole_log("MF stream ended: receiver dropped");
            return;
        }
        if ts_secs >= next_slot - 0.001 {
            if !send_frame(tx, rgba.clone(), &mut sent) {
                ole_log("MF stream ended: receiver dropped");
                return;
            }
            while next_slot <= ts_secs {
                next_slot += step;
            }
        }
        last_frame = Some(rgba);
    }
    let _ = tx.send(VideoMsg::Ended);
}

#[cfg(windows)]
struct MfAudioFmt {
    channels: u16,
    sample_rate: u32,
    bits: u32,
    is_float: bool,
}

#[cfg(windows)]
fn mf_audio_fmt_of(mt: &MF::IMFMediaType) -> Option<MfAudioFmt> {
    let sub = mf_mt_guid(mt, &MF::MF_MT_SUBTYPE)?;
    let channels = mf_mt_u32(mt, &MF::MF_MT_AUDIO_NUM_CHANNELS)? as u16;
    let rate = mf_mt_u32(mt, &MF::MF_MT_AUDIO_SAMPLES_PER_SECOND)?;
    let bits = mf_mt_u32(mt, &MF::MF_MT_AUDIO_BITS_PER_SAMPLE)
        .unwrap_or(if sub == MF::MFAudioFormat_Float { 32 } else { 16 });
    Some(MfAudioFmt { channels, sample_rate: rate, bits, is_float: sub == MF::MFAudioFormat_Float })
}

#[cfg(windows)]
fn mf_configure_audio(reader: &MF::IMFSourceReader, pcm48_stereo: bool) -> Option<MfAudioFmt> {
    let stream = mf_first_audio_stream();
    let native = unsafe { reader.GetCurrentMediaType(stream) }
        .ok()
        .and_then(|mt| mf_audio_fmt_of(&mt));
    let (want_ch, want_rate) = if pcm48_stereo {
        (2u32, 48_000u32)
    } else {
        match &native {
            Some(n) => (n.channels as u32, n.sample_rate),
            None => (2, 48_000),
        }
    };
    if let Ok(mt) = unsafe { MF::MFCreateMediaType() } {
        unsafe {
            let _ = mt.SetGUID(&MF::MF_MT_MAJOR_TYPE, &MF::MFMediaType_Audio);
            let _ = mt.SetGUID(&MF::MF_MT_SUBTYPE, &MF::MFAudioFormat_PCM);
            let _ = mt.SetUINT32(&MF::MF_MT_AUDIO_NUM_CHANNELS, want_ch);
            let _ = mt.SetUINT32(&MF::MF_MT_AUDIO_SAMPLES_PER_SECOND, want_rate);
            let _ = mt.SetUINT32(&MF::MF_MT_AUDIO_BITS_PER_SAMPLE, 16);
        }
        if unsafe { reader.SetCurrentMediaType(stream, None, &mt) }.is_ok() {
            if let Ok(cur) = unsafe { reader.GetCurrentMediaType(stream) } {
                return mf_audio_fmt_of(&cur);
            }
        }
    }
    native
}

/// Convert one MF audio sample buffer to interleaved s16 at the format's own
/// channel count (channel/rate normalisation happens in the callers).
#[cfg(windows)]
fn mf_audio_bytes_to_s16(bytes: &[u8], fmt: &MfAudioFmt) -> Option<Vec<i16>> {
    if fmt.is_float {
        let mut out = Vec::with_capacity(bytes.len() / 4);
        for c in bytes.chunks_exact(4) {
            let f = f32::from_le_bytes([c[0], c[1], c[2], c[3]]);
            out.push((f.clamp(-1.0, 1.0) * 32767.0) as i16);
        }
        Some(out)
    } else if fmt.bits == 16 {
        Some(bytes.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect())
    } else {
        None
    }
}

/// Naive per-chunk linear resample + mono->stereo duplication, for the
/// in-preview video audio pipe (which is fixed at stereo/48kHz).
#[cfg(windows)]
fn mf_normalize_to_stereo48(samples: &[i16], channels: u16, rate: u32) -> Vec<i16> {
    let ch = channels.max(1) as usize;
    let frames = samples.len() / ch;
    if frames == 0 {
        return Vec::new();
    }
    let frame_at = |i: usize| -> [i16; 2] {
        let s = &samples[i * ch..(i + 1) * ch];
        if ch == 1 {
            [s[0], s[0]]
        } else {
            [s[0], s[1.min(ch - 1)]]
        }
    };
    if rate == 48_000 {
        let mut out = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            out.extend_from_slice(&frame_at(i));
        }
        return out;
    }
    let out_frames = (frames as u64 * 48_000 / rate as u64).max(1) as usize;
    let mut out = Vec::with_capacity(out_frames * 2);
    for i in 0..out_frames {
        let pos = i as f64 * rate as f64 / 48_000.0;
        let i0 = (pos as usize).min(frames - 1);
        let i1 = (i0 + 1).min(frames - 1);
        let frac = (pos - i0 as f64) as f32;
        let a = frame_at(i0);
        let b = frame_at(i1);
        out.push((a[0] as f32 * (1.0 - frac) + b[0] as f32 * frac) as i16);
        out.push((a[1] as f32 * (1.0 - frac) + b[1] as f32 * frac) as i16);
    }
    out
}

/// Streaming audio thread body (MF) for in-preview video sound: s16 stereo
/// 48kHz chunks, mirroring the ffmpeg PCM pipe thread.
#[cfg(windows)]
fn mf_stream_audio_pcm(path: &Path, offset_secs: f64, tx: &mpsc::SyncSender<Vec<i16>>) {
    let Some(_guard) = MfGuard::new() else { return };
    let Some(reader) = mf_create_reader(path) else { return };
    let Some(fmt) = mf_configure_audio(&reader, true) else { return };
    if offset_secs > 0.05 {
        mf_seek(&reader, offset_secs, mf_first_audio_stream());
    }
    let stream = mf_first_audio_stream();
    let mut dropped = 0u32;
    loop {
        let Some((sample, flags, ts)) = mf_read_sample(&reader, stream) else {
            break;
        };
        if flags & MF::MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            break;
        }
        let ts_secs = ts as f64 / 10_000_000.0;
        if offset_secs > 0.05 && ts_secs + 0.001 < offset_secs && dropped < 5000 {
            dropped += 1;
            continue;
        }
        let Some(bytes) = mf_sample_bytes(&sample) else { continue };
        let Some(s16) = mf_audio_bytes_to_s16(&bytes, &fmt) else { break };
        let norm = mf_normalize_to_stereo48(&s16, fmt.channels, fmt.sample_rate);
        if norm.is_empty() {
            continue;
        }
        if tx.send(norm).is_err() {
            break;
        }
    }
}

/// Decode an audio file to a PCM16 WAV with Media Foundation (for the
/// audio-preview fallback when rodio's decoder fails, e.g. some M4A/AAC).
/// Returns true if a non-empty WAV was written.
#[cfg(windows)]
fn mf_decode_audio_to_wav(path: &Path, wav_path: &Path) -> bool {
    use std::io::{Seek as _, SeekFrom, Write as _};
    let Some(_guard) = MfGuard::new() else { return false };
    let Some(reader) = mf_create_reader(path) else { return false };
    let Some(fmt) = mf_configure_audio(&reader, false) else { return false };
    let Ok(mut file) = std::fs::File::create(wav_path) else { return false };
    // placeholder header, patched with real sizes at the end
    let header = [0u8; 44];
    if file.write_all(&header).is_err() {
        return false;
    }
    let stream = mf_first_audio_stream();
    let mut data_bytes: u64 = 0;
    loop {
        let Some((sample, flags, _ts)) = mf_read_sample(&reader, stream) else {
            break;
        };
        if flags & MF::MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            break;
        }
        let Some(bytes) = mf_sample_bytes(&sample) else { continue };
        let Some(s16) = mf_audio_bytes_to_s16(&bytes, &fmt) else {
            break;
        };
        let mut buf = Vec::with_capacity(s16.len() * 2);
        for s in s16 {
            buf.extend_from_slice(&s.to_le_bytes());
        }
        if file.write_all(&buf).is_err() {
            break;
        }
        data_bytes += buf.len() as u64;
    }
    if data_bytes < 4 {
        drop(file);
        let _ = std::fs::remove_file(wav_path);
        return false;
    }
    let ch = fmt.channels.max(1) as u16;
    let rate = fmt.sample_rate.max(1);
    let mut hdr = Vec::with_capacity(44);
    hdr.extend_from_slice(b"RIFF");
    hdr.extend_from_slice(&((36 + data_bytes) as u32).to_le_bytes());
    hdr.extend_from_slice(b"WAVEfmt ");
    hdr.extend_from_slice(&16u32.to_le_bytes());
    hdr.extend_from_slice(&1u16.to_le_bytes()); // PCM
    hdr.extend_from_slice(&ch.to_le_bytes());
    hdr.extend_from_slice(&rate.to_le_bytes());
    hdr.extend_from_slice(&(rate * ch as u32 * 2).to_le_bytes());
    hdr.extend_from_slice(&(ch * 2).to_le_bytes());
    hdr.extend_from_slice(&16u16.to_le_bytes());
    hdr.extend_from_slice(b"data");
    hdr.extend_from_slice(&(data_bytes as u32).to_le_bytes());
    if file.seek(SeekFrom::Start(0)).is_err() || file.write_all(&hdr).is_err() {
        return false;
    }
    file.flush().is_ok()
}

fn find_media_tool(name: &str) -> Option<PathBuf> {
    let exe_name = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    if name == "ffmpeg" {
        if let Ok(env) = std::env::var("BETTERWINRAR_FFMPEG") {
            let p = PathBuf::from(env.trim());
            if p.is_file() {
                return Some(p);
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let c = dir.join(&exe_name);
            if c.is_file() {
                return Some(c);
            }
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let c = dir.join(&exe_name);
            if c.is_file() {
                return Some(c);
            }
        }
    }
    #[cfg(windows)]
    {
        let c = PathBuf::from(r"C:\ffmpeg\bin").join(&exe_name);
        if c.is_file() {
            return Some(c);
        }
    }
    None
}

fn decode_static_image(path: &Path, label: &str) -> Result<(Vec<DecodedFrame>, String), String> {
    let img = image::ImageReader::open(path)
        .map_err(|e| e.to_string())?
        .with_guessed_format()
        .map_err(|e| e.to_string())?
        .decode()
        .map_err(|e| format!("cannot decode image: {e}"))?;
    let img = if img.width().max(img.height()) > 1600 {
        img.thumbnail(1600, 1600)
    } else {
        img
    };
    let (w, h) = (img.width(), img.height());
    let rgba = img.to_rgba8();
    Ok((
        vec![DecodedFrame { w, h, bytes: rgba.into_raw(), delay_ms: 100 }],
        format!("{w}x{h} {label}"),
    ))
}

fn video_thumb_and_info(path: &Path, _entry_name: &str) -> (Vec<DecodedFrame>, String, Option<f64>) {
    let size_bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let mut frames = Vec::new();
    let mut duration: Option<f64> = None;
    if let Some(ffmpeg) = find_media_tool("ffmpeg") {
        // duration via ffprobe (sibling of ffmpeg, else PATH)
        let ffprobe_candidate = ffmpeg.with_file_name(if cfg!(windows) { "ffprobe.exe" } else { "ffprobe" });
        let ffprobe = if ffprobe_candidate.is_file() {
            Some(ffprobe_candidate)
        } else {
            find_media_tool("ffprobe")
        };
        // Probe the duration on a side thread while the thumbnail frame is
        // extracted below, instead of serializing two process spawns.
        let duration_thread = ffprobe.map(|probe| {
            let path_c = path.to_path_buf();
            std::thread::spawn(move || {
                let mut cmd = std::process::Command::new(&probe);
                cmd.args(["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0"])
                    .arg(&path_c);
                hide_child_console(&mut cmd);
                cmd.output()
                    .ok()
                    .and_then(|out| String::from_utf8(out.stdout).ok())
                    .and_then(|txt| txt.trim().parse::<f64>().ok())
            })
        });
        // thumbnail frame at 2s (falls back to first frame if seek fails)
        let thumb_path = path.with_extension("bwr-thumb.jpg");
        let mut cmd = std::process::Command::new(&ffmpeg);
        cmd.args(["-hide_banner", "-loglevel", "error", "-ss", "2", "-i"])
            .arg(path)
            .args(["-frames:v", "1", "-y"])
            .arg(&thumb_path);
        hide_child_console(&mut cmd);
        let ok = cmd.output().map(|o| o.status.success()).unwrap_or(false);
        if !ok || !thumb_path.is_file() {
            let mut cmd2 = std::process::Command::new(&ffmpeg);
            cmd2.args(["-hide_banner", "-loglevel", "error", "-i"])
                .arg(path)
                .args(["-frames:v", "1", "-y"])
                .arg(&thumb_path);
            hide_child_console(&mut cmd2);
            let _ = cmd2.output();
        }
        if thumb_path.is_file() {
            if let Ok((f, _)) = decode_static_image(&thumb_path, "JPG") {
                frames = f;
            }
        }
        if let Some(h) = duration_thread {
            if let Ok(Some(d)) = h.join() {
                duration = Some(d);
            }
        }
    }
    // No ffmpeg (or it produced nothing): Media Foundation thumbnail/duration.
    #[cfg(windows)]
    if frames.is_empty() || duration.is_none() {
        if duration.is_none() {
            if let Some(info) = mf_probe(path) {
                duration = info.duration_secs;
            }
        }
        if frames.is_empty() {
            for at in [2.0f64, 0.0] {
                if let Some((bytes, w, h)) = mf_extract_frame(path, at) {
                    frames = vec![DecodedFrame { w, h, bytes, delay_ms: 100 }];
                    break;
                }
            }
        }
    }
    let info = format!(
        "Video{} - {}",
        duration.map(|d| format!(" - {}", fmt_duration_clock(d))).unwrap_or_default(),
        format_bytes(size_bytes)
    );
    (frames, info, duration)
}

fn downscale_dims(w: u32, h: u32, max_dim: u32) -> (u32, u32) {
    let longest = w.max(h);
    if longest <= max_dim || longest == 0 {
        (w, h)
    } else {
        let scale = max_dim as f64 / longest as f64;
        (
            ((w as f64 * scale).round() as u32).max(1),
            ((h as f64 * scale).round() as u32).max(1),
        )
    }
}

/// Decode a preview-cached image file. GIFs are decoded frame-by-frame
/// (composited) so the preview can animate; other formats yield one frame.
fn decode_preview_file(path: &Path, entry_name: &str) -> Result<(Vec<DecodedFrame>, String), String> {
    use image::{AnimationDecoder as _, ImageDecoder as _};
    let ext = entry_name
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_lowercase();
    if ext == "gif" {
        let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
        let decoder = image::codecs::gif::GifDecoder::new(std::io::BufReader::new(file))
            .map_err(|e| format!("cannot decode GIF: {e}"))?;
        let (w, h) = decoder.dimensions();
        let mut canvas = image::RgbaImage::new(w, h);
        let mut frames = Vec::new();
        for frame_res in decoder.into_frames() {
            let frame = frame_res.map_err(|e| format!("cannot decode GIF frame: {e}"))?;
            image::imageops::overlay(&mut canvas, frame.buffer(), frame.left() as i64, frame.top() as i64);
            let (dn, dd) = frame.delay().numer_denom_ms();
            let delay_ms = (if dd == 0 { 100 } else { (dn + dd / 2) / dd }).max(20);
            let (fw, fh) = downscale_dims(w, h, 900);
            let snap = if fw == w && fh == h {
                canvas.clone()
            } else {
                image::imageops::resize(&canvas, fw, fh, image::imageops::FilterType::Lanczos3)
            };
            frames.push(DecodedFrame { w: fw, h: fh, bytes: snap.into_raw(), delay_ms });
            if frames.len() >= 60 {
                break;
            }
        }
        if frames.is_empty() {
            return Err("GIF contained no frames".into());
        }
        let n = frames.len();
        return Ok((frames, format!("{w}x{h} GIF - {n} frames")));
    }
    decode_static_image(path, &ext.to_uppercase())
}

fn build_preview_textures(ctx: &egui::Context, frames: &[DecodedFrame]) -> Vec<egui::TextureHandle> {
    frames
        .iter()
        .map(|f| {
            ctx.load_texture(
                format!("bwr-preview-{}x{}", f.w, f.h),
                egui::ColorImage::from_rgba_unmultiplied([f.w as usize, f.h as usize], &f.bytes),
                egui::TextureOptions::default(),
            )
        })
        .collect()
}

/// Diagnostic log for the OLE drag path, enabled by setting
/// BETTERWINRAR_DRAG_LOG to a file path (or "1" for %TEMP%\betterwinrar-ole.log).
/// Silent when unset so normal users see no overhead or files.
fn ole_log_path() -> Option<PathBuf> {
    static LOG_PATH: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    LOG_PATH
        .get_or_init(|| match std::env::var("BETTERWINRAR_DRAG_LOG") {
            Ok(v) if v == "1" => {
                Some(std::env::temp_dir().join("betterwinrar-ole.log"))
            }
            Ok(v) if !v.trim().is_empty() => Some(PathBuf::from(v.trim())),
            _ => None,
        })
        .clone()
}

fn ole_log(msg: &str) {
    if let Some(p) = ole_log_path() {
        use std::io::Write;
        static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        let ms = START.get_or_init(Instant::now).elapsed().as_millis();
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&p) {
            let _ = writeln!(f, "[{ms}ms] {msg}");
        }
    }
}

#[cfg(windows)]
fn active_window_hwnd() -> usize {
    unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow() as usize }
}

#[cfg(not(windows))]
fn active_window_hwnd() -> usize {
    0
}

/// Build a DROPFILES byte block (shared by clipboard and OLE drag data).
#[cfg(windows)]
fn build_dropfiles_bytes(paths: &[PathBuf]) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;
    let mut data: Vec<u8> = Vec::new();
    // DROPFILES layout: pFiles (offset), pt POINT (8 bytes), fNC, fWide
    data.extend_from_slice(&20u32.to_le_bytes()); // pFiles offset
    data.extend_from_slice(&0i32.to_le_bytes()); // pt.x
    data.extend_from_slice(&0i32.to_le_bytes()); // pt.y
    data.extend_from_slice(&0u32.to_le_bytes()); // fNC (fPrint)
    data.extend_from_slice(&1u32.to_le_bytes()); // fWide
    for p in paths {
        for u in p.as_os_str().encode_wide() {
            data.extend_from_slice(&u.to_le_bytes());
        }
        data.extend_from_slice(&0u16.to_le_bytes());
    }
    data.extend_from_slice(&0u16.to_le_bytes());
    data
}

// ---- Minimal COM drag-and-drop source (CF_HDROP) for true OLE dragging ----
// windows-sys does not expose vtable structs, so the vtables are defined
// here in the standard COM layout and paired with our object structs.

#[cfg(windows)]
const HR_OK: i32 = 0;
#[cfg(windows)]
const HR_S_FALSE: i32 = 1;
#[cfg(windows)]
const HR_E_NOTIMPL: i32 = 0x8000_4001u32 as i32;
#[cfg(windows)]
const HR_E_NOINTERFACE: i32 = 0x8000_4002u32 as i32;
#[cfg(windows)]
const HR_E_INVALIDARG: i32 = 0x8007_0057u32 as i32;
#[cfg(windows)]
const HR_E_OUTOFMEMORY: i32 = 0x8007_000Eu32 as i32;
#[cfg(windows)]
const HR_DV_E_FORMATETC: i32 = 0x8004_0064u32 as i32;
#[cfg(windows)]
const HR_DV_E_TYMED: i32 = 0x8004_0065u32 as i32;
#[cfg(windows)]
const HR_DV_E_DVASPECT: i32 = 0x8004_0066u32 as i32;
#[cfg(windows)]
const HR_OLE_E_ADVISENOTSUPPORTED: i32 = 0x8004_0003u32 as i32;

#[cfg(windows)]
const IID_IUNKNOWN_BYTES: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 0xC0, 0, 0, 0, 0, 0, 0, 0x46];
#[cfg(windows)]
const IID_IDATAOBJECT_BYTES: [u8; 16] = [0x0E, 0x01, 0, 0, 0, 0, 0, 0, 0xC0, 0, 0, 0, 0, 0, 0, 0x46];
#[cfg(windows)]
const IID_IDROPSOURCE_BYTES: [u8; 16] = [0x21, 0x01, 0, 0, 0, 0, 0, 0, 0xC0, 0, 0, 0, 0, 0, 0, 0x46];
#[cfg(windows)]
const IID_IENUMFORMATETC_BYTES: [u8; 16] = [0x03, 0x01, 0, 0, 0, 0, 0, 0, 0xC0, 0, 0, 0, 0, 0, 0, 0x46];

#[cfg(windows)]
fn guid_matches(guid: *const windows_sys::core::GUID, pattern: &[u8; 16]) -> bool {
    if guid.is_null() {
        return false;
    }
    unsafe { std::slice::from_raw_parts(guid as *const u8, 16) == pattern.as_slice() }
}

#[cfg(windows)]
type OleFn0 = unsafe extern "system" fn(*mut std::ffi::c_void) -> u32;

#[cfg(windows)]
#[repr(C)]
struct DropDataObject {
    vtbl: *const DataObjectVtbl,
    ref_count: std::sync::atomic::AtomicU32,
    files: Vec<PathBuf>,
}

#[cfg(windows)]
#[repr(C)]
struct DataObjectVtbl {
    query_interface: unsafe extern "system" fn(*mut std::ffi::c_void, *const windows_sys::core::GUID, *mut *mut std::ffi::c_void) -> i32,
    add_ref: OleFn0,
    release: OleFn0,
    get_data: unsafe extern "system" fn(*mut std::ffi::c_void, *const windows_sys::Win32::System::Com::FORMATETC, *mut windows_sys::Win32::System::Com::STGMEDIUM) -> i32,
    get_data_here: unsafe extern "system" fn(*mut std::ffi::c_void, *const windows_sys::Win32::System::Com::FORMATETC, *mut windows_sys::Win32::System::Com::STGMEDIUM) -> i32,
    query_get_data: unsafe extern "system" fn(*mut std::ffi::c_void, *const windows_sys::Win32::System::Com::FORMATETC) -> i32,
    get_canonical_format_etc: unsafe extern "system" fn(*mut std::ffi::c_void, *const windows_sys::Win32::System::Com::FORMATETC, *mut windows_sys::Win32::System::Com::FORMATETC) -> i32,
    set_data: unsafe extern "system" fn(*mut std::ffi::c_void, *const windows_sys::Win32::System::Com::FORMATETC, *const windows_sys::Win32::System::Com::STGMEDIUM, i32) -> i32,
    enum_format_etc: unsafe extern "system" fn(*mut std::ffi::c_void, u32, *mut *mut std::ffi::c_void) -> i32,
    dadvise: unsafe extern "system" fn(*mut std::ffi::c_void, *const windows_sys::Win32::System::Com::FORMATETC, u32, *mut std::ffi::c_void, *mut u32) -> i32,
    d_nadvise: unsafe extern "system" fn(*mut std::ffi::c_void, u32) -> i32,
    enum_dadvise: unsafe extern "system" fn(*mut std::ffi::c_void, *mut *mut std::ffi::c_void) -> i32,
}

#[cfg(windows)]
#[repr(C)]
#[allow(dead_code)]
struct EnumFormatsImpl {
    vtbl: *const EnumFormatsVtbl,
    ref_count: std::sync::atomic::AtomicU32,
    index: std::sync::atomic::AtomicU32,
}

#[cfg(windows)]
#[repr(C)]
struct EnumFormatsVtbl {
    query_interface: unsafe extern "system" fn(*mut std::ffi::c_void, *const windows_sys::core::GUID, *mut *mut std::ffi::c_void) -> i32,
    add_ref: OleFn0,
    release: OleFn0,
    next: unsafe extern "system" fn(*mut std::ffi::c_void, u32, *mut windows_sys::Win32::System::Com::FORMATETC, *mut u32) -> i32,
    skip: unsafe extern "system" fn(*mut std::ffi::c_void, u32) -> i32,
    reset: unsafe extern "system" fn(*mut std::ffi::c_void) -> i32,
    clone: unsafe extern "system" fn(*mut std::ffi::c_void, *mut *mut std::ffi::c_void) -> i32,
}

#[cfg(windows)]
#[repr(C)]
struct DropSourceImpl {
    vtbl: *const DropSourceVtbl,
    ref_count: std::sync::atomic::AtomicU32,
}

#[cfg(windows)]
#[repr(C)]
struct DropSourceVtbl {
    query_interface: unsafe extern "system" fn(*mut std::ffi::c_void, *const windows_sys::core::GUID, *mut *mut std::ffi::c_void) -> i32,
    add_ref: OleFn0,
    release: OleFn0,
    query_continue_drag: unsafe extern "system" fn(*mut std::ffi::c_void, i32, u32) -> i32,
    give_feedback: unsafe extern "system" fn(*mut std::ffi::c_void, u32) -> i32,
}

#[cfg(windows)]
fn guid_short(guid: *const windows_sys::core::GUID) -> String {
    if guid.is_null() {
        return "null".into();
    }
    let b = unsafe { std::slice::from_raw_parts(guid as *const u8, 16) };
    format!("{:02X}{:02X}{:02X}{:02X}-{:02X}{:02X}", b[0], b[1], b[2], b[3], b[4], b[5])
}

#[cfg(windows)]
unsafe extern "system" fn data_query_interface(this: *mut std::ffi::c_void, riid: *const windows_sys::core::GUID, ppv: *mut *mut std::ffi::c_void) -> i32 {
    ole_log(&format!("IDataObject::QueryInterface iid={}", guid_short(riid)));
    if ppv.is_null() || riid.is_null() {
        return HR_E_INVALIDARG;
    }
    if guid_matches(riid, &IID_IUNKNOWN_BYTES) || guid_matches(riid, &IID_IDATAOBJECT_BYTES) {
        *ppv = this;
        data_add_ref(this);
        HR_OK
    } else {
        *ppv = std::ptr::null_mut();
        HR_E_NOINTERFACE
    }
}

#[cfg(windows)]
unsafe extern "system" fn data_add_ref(this: *mut std::ffi::c_void) -> u32 {
    let obj = &*(this as *const DropDataObject);
    let n = obj.ref_count.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
    ole_log(&format!("IDataObject::AddRef -> {n}"));
    n
}

#[cfg(windows)]
unsafe extern "system" fn data_release(this: *mut std::ffi::c_void) -> u32 {
    let obj = &*(this as *const DropDataObject);
    let prev = obj.ref_count.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    ole_log(&format!("IDataObject::Release prev={prev}"));
    if prev == 1 {
        drop(unsafe { Box::from_raw(this as *mut DropDataObject) });
        0
    } else {
        prev - 1
    }
}

#[cfg(windows)]
fn check_format(fmt: &windows_sys::Win32::System::Com::FORMATETC) -> i32 {
    // CF_HDROP = 15, TYMED_HGLOBAL = 1, DVASPECT_CONTENT = 1 (DVASPECT_ALL = 0 also accepted)
    if fmt.cfFormat != 15 {
        return HR_DV_E_FORMATETC;
    }
    if fmt.tymed & 1 == 0 {
        return HR_DV_E_TYMED;
    }
    if fmt.dwAspect != 0 && fmt.dwAspect != 1 {
        return HR_DV_E_DVASPECT;
    }
    HR_OK
}

#[cfg(windows)]
unsafe extern "system" fn data_get_data(this: *mut std::ffi::c_void, fmt: *const windows_sys::Win32::System::Com::FORMATETC, medium: *mut windows_sys::Win32::System::Com::STGMEDIUM) -> i32 {
    use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT};
    if fmt.is_null() || medium.is_null() {
        return HR_E_INVALIDARG;
    }
    let check = check_format(&*fmt);
    ole_log(&format!(
        "IDataObject::GetData cf={} tymed={} aspect={} lindex={} -> 0x{:08X}",
        (*fmt).cfFormat, (*fmt).tymed, (*fmt).dwAspect, (*fmt).lindex, check as u32
    ));
    if check != HR_OK {
        return check;
    }
    let obj = &*(this as *const DropDataObject);
    let bytes = build_dropfiles_bytes(&obj.files);
    let hmem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len());
    if hmem.is_null() {
        return HR_E_OUTOFMEMORY;
    }
    let ptr = GlobalLock(hmem);
    if ptr.is_null() {
        let _ = windows_sys::Win32::Foundation::GlobalFree(hmem);
        return HR_E_OUTOFMEMORY;
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
    GlobalUnlock(hmem);
    (*medium).tymed = 1; // TYMED_HGLOBAL
    (*medium).u.hGlobal = hmem;
    (*medium).pUnkForRelease = std::ptr::null_mut();
    HR_OK
}

#[cfg(windows)]
unsafe extern "system" fn data_get_data_here(_this: *mut std::ffi::c_void, _fmt: *const windows_sys::Win32::System::Com::FORMATETC, _medium: *mut windows_sys::Win32::System::Com::STGMEDIUM) -> i32 {
    HR_E_NOTIMPL
}

#[cfg(windows)]
unsafe extern "system" fn data_query_get_data(_this: *mut std::ffi::c_void, fmt: *const windows_sys::Win32::System::Com::FORMATETC) -> i32 {
    if fmt.is_null() {
        return HR_E_INVALIDARG;
    }
    let r = check_format(&*fmt);
    ole_log(&format!(
        "IDataObject::QueryGetData cf={} tymed={} aspect={} lindex={} -> 0x{:08X}",
        (*fmt).cfFormat, (*fmt).tymed, (*fmt).dwAspect, (*fmt).lindex, r as u32
    ));
    r
}

#[cfg(windows)]
unsafe extern "system" fn data_get_canonical(_this: *mut std::ffi::c_void, _fmt: *const windows_sys::Win32::System::Com::FORMATETC, _out: *mut windows_sys::Win32::System::Com::FORMATETC) -> i32 {
    HR_E_NOTIMPL
}

#[cfg(windows)]
unsafe extern "system" fn data_set_data(_this: *mut std::ffi::c_void, _fmt: *const windows_sys::Win32::System::Com::FORMATETC, _medium: *const windows_sys::Win32::System::Com::STGMEDIUM, _release: i32) -> i32 {
    HR_E_NOTIMPL
}

#[cfg(windows)]
unsafe extern "system" fn data_enum_format_etc(_this: *mut std::ffi::c_void, dir: u32, ppenum: *mut *mut std::ffi::c_void) -> i32 {
    if ppenum.is_null() {
        return HR_E_INVALIDARG;
    }
    ole_log(&format!("IDataObject::EnumFormatEtc dir={dir}"));
    if dir != 1 {
        // DATADIR_GET = 1
        return HR_E_NOTIMPL;
    }
    let obj = Box::new(EnumFormatsImpl {
        vtbl: &ENUM_FORMATS_VTBL,
        ref_count: std::sync::atomic::AtomicU32::new(1),
        index: std::sync::atomic::AtomicU32::new(0),
    });
    *ppenum = Box::into_raw(obj) as *mut std::ffi::c_void;
    HR_OK
}

#[cfg(windows)]
unsafe extern "system" fn data_dadvise(_this: *mut std::ffi::c_void, _fmt: *const windows_sys::Win32::System::Com::FORMATETC, _advf: u32, _advise: *mut std::ffi::c_void, _conn: *mut u32) -> i32 {
    HR_OLE_E_ADVISENOTSUPPORTED
}

#[cfg(windows)]
unsafe extern "system" fn data_d_nadvise(_this: *mut std::ffi::c_void, _conn: u32) -> i32 {
    HR_E_NOTIMPL
}

#[cfg(windows)]
unsafe extern "system" fn data_enum_dadvise(_this: *mut std::ffi::c_void, _ppenum: *mut *mut std::ffi::c_void) -> i32 {
    HR_E_NOTIMPL
}

#[cfg(windows)]
static DATA_OBJECT_VTBL: DataObjectVtbl = DataObjectVtbl {
    query_interface: data_query_interface,
    add_ref: data_add_ref,
    release: data_release,
    get_data: data_get_data,
    get_data_here: data_get_data_here,
    query_get_data: data_query_get_data,
    get_canonical_format_etc: data_get_canonical,
    set_data: data_set_data,
    enum_format_etc: data_enum_format_etc,
    dadvise: data_dadvise,
    d_nadvise: data_d_nadvise,
    enum_dadvise: data_enum_dadvise,
};

#[cfg(windows)]
unsafe extern "system" fn enum_query_interface(this: *mut std::ffi::c_void, riid: *const windows_sys::core::GUID, ppv: *mut *mut std::ffi::c_void) -> i32 {
    ole_log(&format!("IEnumFORMATETC::QueryInterface iid={}", guid_short(riid)));
    if ppv.is_null() || riid.is_null() {
        return HR_E_INVALIDARG;
    }
    if guid_matches(riid, &IID_IUNKNOWN_BYTES) || guid_matches(riid, &IID_IENUMFORMATETC_BYTES) {
        *ppv = this;
        enum_add_ref(this);
        HR_OK
    } else {
        *ppv = std::ptr::null_mut();
        HR_E_NOINTERFACE
    }
}

#[cfg(windows)]
unsafe extern "system" fn enum_add_ref(this: *mut std::ffi::c_void) -> u32 {
    let obj = &*(this as *const EnumFormatsImpl);
    obj.ref_count.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1
}

#[cfg(windows)]
unsafe extern "system" fn enum_release(this: *mut std::ffi::c_void) -> u32 {
    let obj = &*(this as *const EnumFormatsImpl);
    let prev = obj.ref_count.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    if prev == 1 {
        drop(unsafe { Box::from_raw(this as *mut EnumFormatsImpl) });
        0
    } else {
        prev - 1
    }
}

#[cfg(windows)]
fn single_formatetc() -> windows_sys::Win32::System::Com::FORMATETC {
    windows_sys::Win32::System::Com::FORMATETC {
        cfFormat: 15, // CF_HDROP
        ptd: std::ptr::null_mut(),
        dwAspect: 1, // DVASPECT_CONTENT
        lindex: -1,
        tymed: 1, // TYMED_HGLOBAL
    }
}

#[cfg(windows)]
unsafe extern "system" fn enum_next(this: *mut std::ffi::c_void, celt: u32, rgelt: *mut windows_sys::Win32::System::Com::FORMATETC, pcelt_fetched: *mut u32) -> i32 {
    ole_log(&format!("IEnumFORMATETC::Next celt={celt}"));
    if rgelt.is_null() {
        return HR_E_INVALIDARG;
    }
    let obj = &*(this as *const EnumFormatsImpl);
    let mut written = 0u32;
    while written < celt {
        let idx = obj.index.load(std::sync::atomic::Ordering::Relaxed);
        if idx >= 1 {
            break;
        }
        *rgelt.add(written as usize) = single_formatetc();
        obj.index.store(idx + 1, std::sync::atomic::Ordering::Relaxed);
        written += 1;
    }
    if !pcelt_fetched.is_null() {
        *pcelt_fetched = written;
    }
    if written == celt {
        HR_OK
    } else {
        HR_S_FALSE
    }
}

#[cfg(windows)]
unsafe extern "system" fn enum_skip(this: *mut std::ffi::c_void, celt: u32) -> i32 {
    let obj = &*(this as *const EnumFormatsImpl);
    let new_idx = obj.index.load(std::sync::atomic::Ordering::Relaxed) + celt;
    obj.index.store(new_idx, std::sync::atomic::Ordering::Relaxed);
    if new_idx <= 1 {
        HR_OK
    } else {
        HR_S_FALSE
    }
}

#[cfg(windows)]
unsafe extern "system" fn enum_reset(this: *mut std::ffi::c_void) -> i32 {
    let obj = &*(this as *const EnumFormatsImpl);
    obj.index.store(0, std::sync::atomic::Ordering::Relaxed);
    HR_OK
}

#[cfg(windows)]
unsafe extern "system" fn enum_clone(this: *mut std::ffi::c_void, ppenum: *mut *mut std::ffi::c_void) -> i32 {
    if ppenum.is_null() {
        return HR_E_INVALIDARG;
    }
    let obj = &*(this as *const EnumFormatsImpl);
    let cloned = Box::new(EnumFormatsImpl {
        vtbl: &ENUM_FORMATS_VTBL,
        ref_count: std::sync::atomic::AtomicU32::new(1),
        index: std::sync::atomic::AtomicU32::new(obj.index.load(std::sync::atomic::Ordering::Relaxed)),
    });
    *ppenum = Box::into_raw(cloned) as *mut std::ffi::c_void;
    HR_OK
}

#[cfg(windows)]
static ENUM_FORMATS_VTBL: EnumFormatsVtbl = EnumFormatsVtbl {
    query_interface: enum_query_interface,
    add_ref: enum_add_ref,
    release: enum_release,
    next: enum_next,
    skip: enum_skip,
    reset: enum_reset,
    clone: enum_clone,
};

#[cfg(windows)]
fn drag_query_continue(f_escape: i32, key_state: u32) -> i32 {
    // DRAGDROP_S_CANCEL = 0x40101, DRAGDROP_S_DROP = 0x40100, MK_LBUTTON = 0x0001
    static CALLS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    let result = if f_escape != 0 {
        0x40101
    } else if key_state & 0x0001 == 0 {
        0x40100
    } else {
        HR_OK
    };
    if ole_log_path().is_some() && (result != HR_OK || n == 1 || n % 50 == 0) {
        ole_log(&format!(
            "IDropSource::QueryContinueDrag #{n} fEscape={f_escape} keyState=0x{key_state:X} -> 0x{result:08X}"
        ));
    }
    result
}

#[cfg(windows)]
unsafe extern "system" fn source_query_interface(this: *mut std::ffi::c_void, riid: *const windows_sys::core::GUID, ppv: *mut *mut std::ffi::c_void) -> i32 {
    ole_log(&format!("IDropSource::QueryInterface iid={}", guid_short(riid)));
    if ppv.is_null() || riid.is_null() {
        return HR_E_INVALIDARG;
    }
    if guid_matches(riid, &IID_IUNKNOWN_BYTES) || guid_matches(riid, &IID_IDROPSOURCE_BYTES) {
        *ppv = this;
        source_add_ref(this);
        HR_OK
    } else {
        *ppv = std::ptr::null_mut();
        HR_E_NOINTERFACE
    }
}

#[cfg(windows)]
unsafe extern "system" fn source_add_ref(this: *mut std::ffi::c_void) -> u32 {
    let obj = &*(this as *const DropSourceImpl);
    let n = obj.ref_count.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
    ole_log(&format!("IDropSource::AddRef -> {n}"));
    n
}

#[cfg(windows)]
unsafe extern "system" fn source_release(this: *mut std::ffi::c_void) -> u32 {
    let obj = &*(this as *const DropSourceImpl);
    let prev = obj.ref_count.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    ole_log(&format!("IDropSource::Release prev={prev}"));
    if prev == 1 {
        drop(unsafe { Box::from_raw(this as *mut DropSourceImpl) });
        0
    } else {
        prev - 1
    }
}

#[cfg(windows)]
unsafe extern "system" fn source_query_continue_drag(_this: *mut std::ffi::c_void, f_escape: i32, key_state: u32) -> i32 {
    drag_query_continue(f_escape, key_state)
}

#[cfg(windows)]
unsafe extern "system" fn source_give_feedback(_this: *mut std::ffi::c_void, effect: u32) -> i32 {
    static CALLS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if ole_log_path().is_some() && (n == 1 || n % 50 == 0) {
        ole_log(&format!("IDropSource::GiveFeedback #{n} effect=0x{effect:X}"));
    }
    0x40102 // DRAGDROP_S_USEDEFAULTCURSORS
}

#[cfg(windows)]
static DROP_SOURCE_VTBL: DropSourceVtbl = DropSourceVtbl {
    query_interface: source_query_interface,
    add_ref: source_add_ref,
    release: source_release,
    query_continue_drag: source_query_continue_drag,
    give_feedback: source_give_feedback,
};

/// Run a real OLE drag-and-drop (CF_HDROP) on the current STA thread.
/// Blocks until the user drops or cancels (standard modal drag loop).
/// Returns Ok(true) if dropped with COPY effect, Ok(false) if cancelled.
#[cfg(windows)]
fn run_ole_drag(paths: Vec<PathBuf>) -> Result<bool, String> {
    use windows_sys::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
    use windows_sys::Win32::System::Ole::{DoDragDrop, DROPEFFECT_COPY};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture};
    ole_log(&format!(
        "run_ole_drag start: {} file(s): {:?}",
        paths.len(),
        paths
    ));
    for p in &paths {
        ole_log(&format!("  path exists={} {}", p.exists(), p.display()));
    }
    let hr_init = unsafe { CoInitializeEx(std::ptr::null_mut(), COINIT_APARTMENTTHREADED as u32) };
    ole_log(&format!("CoInitializeEx(STA) -> 0x{hr_init:08X}"));
    // RPC_E_CHANGED_MODE (0x80010106): thread already in another apartment
    // (winit OleInitialize usually makes us STA, returned as S_FALSE=1, which
    // is success). Changed-mode is still usable for DoDragDrop, but we must
    // NOT CoUninitialize a call that failed.
    let mut need_uninit = hr_init >= 0;
    if hr_init < 0 && hr_init as u32 != 0x8001_0106 {
        return Err(format!("COM init failed for drag-and-drop (0x{hr_init:08X})"));
    }
    if hr_init as u32 == 0x8001_0106 {
        need_uninit = false;
        ole_log("CoInitializeEx: RPC_E_CHANGED_MODE - proceeding in existing apartment, no CoUninitialize");
    }
    let data_obj = Box::into_raw(Box::new(DropDataObject {
        vtbl: &DATA_OBJECT_VTBL,
        ref_count: std::sync::atomic::AtomicU32::new(1),
        files: paths,
    }));
    let drop_src = Box::into_raw(Box::new(DropSourceImpl {
        vtbl: &DROP_SOURCE_VTBL,
        ref_count: std::sync::atomic::AtomicU32::new(1),
    }));
    // winit/egui may hold mouse capture for the row drag that started this
    // drag. DoDragDrop runs its own modal capture loop, so release ours
    // first - otherwise OLE cannot track DragEnter/DragLeave elsewhere.
    unsafe {
        let before = GetCapture();
        let rel = ReleaseCapture();
        let after = GetCapture();
        ole_log(&format!(
            "capture: before=0x{:X} ReleaseCapture={} after=0x{:X} active=0x{:X}",
            before as usize, rel, after as usize, active_window_hwnd()
        ));
    }
    if ole_log_path().is_some() {
        ole_log("calling DoDragDrop ...");
    }
    let mut effect: u32 = 0;
    let hr = unsafe {
        DoDragDrop(
            data_obj as *mut std::ffi::c_void,
            drop_src as *mut std::ffi::c_void,
            DROPEFFECT_COPY,
            &mut effect,
        )
    };
    ole_log(&format!("DoDragDrop -> 0x{hr:08X} effect=0x{effect:X}"));
    unsafe {
        let vt = (*data_obj).vtbl;
        ((*vt).release)(data_obj as *mut std::ffi::c_void);
        let vt2 = (*drop_src).vtbl;
        ((*vt2).release)(drop_src as *mut std::ffi::c_void);
        if need_uninit {
            CoUninitialize();
        }
    }
    if hr == 0x40100 {
        // DRAGDROP_S_DROP
        Ok(effect & DROPEFFECT_COPY != 0)
    } else if hr == 0x40101 {
        // DRAGDROP_S_CANCEL
        Ok(false)
    } else {
        Err(format!("Drag-and-drop failed (0x{hr:08X})"))
    }
}

#[cfg(not(windows))]
fn run_ole_drag(_paths: Vec<PathBuf>) -> Result<bool, String> {
    Err("OLE drag-and-drop is only supported on Windows".into())
}


/// Put a file list on the Windows clipboard (CF_HDROP) so the user can
/// paste (Ctrl+V) in Explorer to copy the extracted temp files there.
#[cfg(windows)]
fn set_clipboard_files(paths: &[PathBuf]) -> Result<(), String> {
    use windows_sys::Win32::{
        Foundation::HANDLE,
        System::{
            DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
            Ole::CF_HDROP,
            Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT},
        },
    };
    let data = build_dropfiles_bytes(paths);
    unsafe {
        let mut opened = false;
        for _ in 0..10 {
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        if !opened {
            return Err("Clipboard is busy (another app is using it) - try again".into());
        }
        let _ = EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, data.len());
        if hmem.is_null() {
            CloseClipboard();
            return Err("Out of memory preparing the clipboard".into());
        }
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            CloseClipboard();
            return Err("Cannot lock clipboard memory".into());
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr as *mut u8, data.len());
        GlobalUnlock(hmem);
        let res = SetClipboardData(CF_HDROP as u32, hmem as HANDLE);
        CloseClipboard();
        if res.is_null() {
            return Err("Cannot set clipboard contents".into());
        }
        Ok(())
    }
}

/// Raw OS cursor position in egui logical points, relative to this
/// window's content origin (so it is directly comparable with
/// `screen_rect()` / hover positions on any monitor). egui stops
/// reporting hover positions outside the window unless a widget
/// captured the pointer, which drag-out detection needs.
#[cfg(windows)]
fn raw_pointer_pos(ctx: &egui::Context) -> Option<egui::Pos2> {
    let mut pt = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
    let ok = unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt)
    };
    if ok == 0 {
        return None;
    }
    let scale = ctx.pixels_per_point();
    let abs = egui::pos2(pt.x as f32 / scale, pt.y as f32 / scale);
    let origin = ctx.input(|i| i.viewport().inner_rect.map(|r| r.min));
    Some(match origin {
        Some(o) => egui::pos2(abs.x - o.x, abs.y - o.y),
        None => abs,
    })
}

#[cfg(not(windows))]
fn raw_pointer_pos(_ctx: &egui::Context) -> Option<egui::Pos2> {
    None
}

/// Fallback drop: send WM_DROPFILES directly to the Explorer window under
/// the cursor (its DefView), which copies the files there synchronously.
/// NOTE: tested on Windows 11 - modern Explorer ignores WM_DROPFILES, so
/// this is kept only as a harmless no-op attempt; the OLE path is primary.
#[cfg(windows)]
#[allow(dead_code)]
fn try_dropfiles_to_explorer(paths: &[PathBuf]) -> bool {
    use windows_sys::Win32::{
        Foundation::{GlobalFree, POINT},
        System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT},
        UI::WindowsAndMessaging::{
            GetClassNameW, GetCursorPos, GetParent, SendMessageW, WindowFromPoint, WM_DROPFILES,
        },
    };
    unsafe {
        let mut pt = POINT { x: 0, y: 0 };
        if GetCursorPos(&mut pt) == 0 {
            return false;
        }
        let start = WindowFromPoint(pt);
        if start.is_null() {
            return false;
        }
        // walk up to SHELLDLL_DefView if present, else the top-level ancestor
        let mut target = start;
        let mut cur = start;
        for _ in 0..8 {
            let mut buf = [0u16; 64];
            let len = GetClassNameW(cur, buf.as_mut_ptr(), buf.len() as i32);
            if len > 0 {
                let cls = String::from_utf16_lossy(&buf[..len as usize]);
                if cls == "SHELLDLL_DefView" {
                    target = cur;
                    break;
                }
            }
            let parent = GetParent(cur);
            if parent.is_null() {
                break;
            }
            target = parent;
            cur = parent;
        }
        let data = build_dropfiles_bytes(paths);
        let hmem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, data.len());
        if hmem.is_null() {
            return false;
        }
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            let _ = GlobalFree(hmem);
            return false;
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr as *mut u8, data.len());
        GlobalUnlock(hmem);
        SendMessageW(target, WM_DROPFILES, hmem as usize, 0);
        // SendMessage is synchronous: the receiver has processed the drop,
        // so freeing our copy afterwards is the documented pattern here.
        let _ = GlobalFree(hmem);
        true
    }
}

#[cfg(not(windows))]
fn try_dropfiles_to_explorer(_paths: &[PathBuf]) -> bool {
    false
}

#[cfg(not(windows))]
fn set_clipboard_files(_paths: &[PathBuf]) -> Result<(), String> {
    Err("Drag-out clipboard copy is only supported on Windows".into())
}

impl eframe::App for BetterWinRarApp {
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // delete temp-extracted hover previews on window close
        purge_preview_cache();
    }

    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let _ = frame;
        if self.drag_hwnd == 0 {
            self.drag_hwnd = active_window_hwnd();
        }
        // Video fullscreen: Esc leaves fullscreen (without closing the
        // preview), and the OS window follows the toggle exactly once.
        let mut esc_consumed = false;
        if self.video_fullscreen && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.video_fullscreen = false;
            esc_consumed = true;
            // Re-anchor the small card under the cursor so hover-dismiss
            // does not immediately kill it after leaving fullscreen.
            self.preview_reanchor = true; self.preview_keep_until = Some(Instant::now() + Duration::from_secs(5));
            self.preview_last_seen = Instant::now();
        }
        if self.video_fullscreen && !self.video_os_fullscreen {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
            self.video_os_fullscreen = true;
        } else if !self.video_fullscreen && self.video_os_fullscreen {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
            self.video_os_fullscreen = false;
        }
        // dropped files
        let drops: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if !drops.is_empty() {
            self.handle_dropped(drops);
        }

        if self.theme_dirty {
            apply_theme(ctx, &self.settings.theme.clone());
            self.theme_dirty = false;
        }

        if self.filter != self.applied_filter || (self.sort_col, self.sort_asc) != self.applied_sort {
            self.recompute_filtered();
        }

        self.poll_job();
        self.poll_updates(ctx);
        self.poll_preview(ctx);
        self.poll_engine_install(ctx);
        self.poll_drag_out(ctx);
        if ctx.input(|i| i.viewport().close_requested()) {
            purge_preview_cache();
        }

        if self.find_focus_pending {
            self.find_focus_pending = false;
            ctx.memory_mut(|m| m.request_focus(egui::Id::new("main_filter")));
        }

        // keyboard shortcuts (not while typing in a text field)
        let has_focus = ctx.memory(|m| m.focused().is_some());
        if !has_focus || ctx.input(|i| i.modifiers.ctrl || i.modifiers.command) {
            let (ctrl_o, ctrl_e, f5, esc, ctrl_a) = ctx.input(|i| {
                (
                    i.key_pressed(egui::Key::O) && (i.modifiers.ctrl || i.modifiers.command),
                    i.key_pressed(egui::Key::E) && (i.modifiers.ctrl || i.modifiers.command),
                    i.key_pressed(egui::Key::F5),
                    i.key_pressed(egui::Key::Escape),
                    i.key_pressed(egui::Key::A) && (i.modifiers.ctrl || i.modifiers.command),
                )
            });
            if esc && !esc_consumed {
                if let Some(job) = &self.job {
                    job.cancel.store(true, Ordering::Relaxed);
                }
                self.cancel_password_prompt();
            }
            if ctrl_a && !has_focus && !self.entries.is_empty() {
                self.selected = if self.filter.is_empty() {
                    self.tree_rows.iter().filter_map(|r| r.entry_idx).collect()
                } else {
                    self.filtered.iter().cloned().collect()
                };
            }
            if ctrl_o {
                if let Some(p) = self.pick_archive() {
                    self.open_archive_job(p, None);
                }
            }
            if ctrl_e && self.archive_path.is_some() {
                self.show_extract_to = true;
            }
            if f5 {
                if let Some(p) = self.archive_path.clone() {
                    let pw = self.current_password.clone();
                    self.open_archive_job(p, pw);
                }
            }
        }

        self.show_top_bar(ctx);
        self.show_bottom_bar(ctx);
        self.show_central(ctx);

        // dialogs on top
        self.show_create_dialog(ctx);
        self.show_extract_to_dialog(ctx);
        self.show_overwrite_dialog(ctx);
        self.show_password_dialog(ctx);
        self.show_engine_prompt_dialog(ctx);
        self.show_convert_dialog(ctx);
        self.show_split_dialog(ctx);
        self.show_join_dialog(ctx);
        self.show_hash_dialog(ctx);
        self.show_settings_dialog(ctx);
        self.show_info_dialog(ctx);
        self.show_delete_dialog(ctx);
        self.show_comment_dialog(ctx);
        self.show_about_dialog(ctx);
        self.show_preview_overlay(ctx);
        self.window_resize_handles(ctx);
        self.show_drag_chip(ctx);

        let hovering_previewable = self
            .preview_hover_entry
            .and_then(|i| self.entries.get(i))
            .map(|e| preview_kind_of(&e.name).map(|k| self.preview_allowed(k)).unwrap_or(false))
            .unwrap_or(false);
        if self.job.is_some() || hovering_previewable || self.preview_state == PreviewState::Loading || self.audio_playing || self.preview_entry.is_some() || self.update_rx.is_some() {
            // keep frames coming while a hover preview is pending/animating,
            // even if the mouse is perfectly still; streaming video wants
            // a tighter cadence so its 30 fps pacing is not starved
            let interval = if (self.video_frame_rx.is_some() && !self.video_paused)
                || self.preview_state == PreviewState::Loading
            {
                16
            } else {
                50
            };
            ctx.request_repaint_after(Duration::from_millis(interval));
        }
    }
}

impl BetterWinRarApp {
    /// Custom window caption buttons (minimize / maximize / close) plus the
    /// BetterWinRAR wordmark, at the top-right of the frameless title bar.
    fn caption_buttons(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // close (rightmost, Windows-style, red on hover)
            let (rect, resp) =
                ui.allocate_exact_size(egui::vec2(46.0, 32.0), egui::Sense::click());
            {
                let painter = ui.painter();
                if resp.hovered() {
                    painter.rect_filled(rect, egui::Rounding::same(0.0), Color32::from_rgb(232, 17, 35));
                }
                let col = if resp.hovered() {
                    Color32::WHITE
                } else {
                    ui.visuals().text_color()
                };
                let c = rect.center();
                let st = egui::Stroke::new(1.6_f32, col);
                painter.line_segment([egui::pos2(c.x - 6.0, c.y - 6.0), egui::pos2(c.x + 6.0, c.y + 6.0)], st);
                painter.line_segment([egui::pos2(c.x - 6.0, c.y + 6.0), egui::pos2(c.x + 6.0, c.y - 6.0)], st);
            }
            if resp.clicked() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            resp.clone().on_hover_text("Close");
            // maximize / restore
            let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
            let (rect, resp) =
                ui.allocate_exact_size(egui::vec2(46.0, 32.0), egui::Sense::click());
            {
                let painter = ui.painter();
                if resp.hovered() {
                    painter.rect_filled(rect, egui::Rounding::same(0.0), ui.visuals().widgets.hovered.bg_fill);
                }
                let st = egui::Stroke::new(1.6_f32, ui.visuals().text_color());
                let c = rect.center();
                if maximized {
                    painter.rect_stroke(
                        egui::Rect::from_min_size(egui::pos2(c.x - 7.0, c.y - 3.0), egui::vec2(11.0, 11.0)),
                        egui::Rounding::same(1.0),
                        st,
                    );
                    painter.rect_stroke(
                        egui::Rect::from_min_size(egui::pos2(c.x - 4.0, c.y - 6.0), egui::vec2(11.0, 11.0)),
                        egui::Rounding::same(1.0),
                        st,
                    );
                } else {
                    painter.rect_stroke(
                        egui::Rect::from_min_size(egui::pos2(c.x - 6.0, c.y - 6.0), egui::vec2(12.0, 12.0)),
                        egui::Rounding::same(1.0),
                        st,
                    );
                }
            }
            if resp.clicked() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
            }
            resp.clone()
                .on_hover_text(if maximized { "Restore" } else { "Maximize" });
            // minimize
            let (rect, resp) =
                ui.allocate_exact_size(egui::vec2(46.0, 32.0), egui::Sense::click());
            {
                let painter = ui.painter();
                if resp.hovered() {
                    painter.rect_filled(rect, egui::Rounding::same(0.0), ui.visuals().widgets.hovered.bg_fill);
                }
                let c = rect.center();
                painter.line_segment(
                    [egui::pos2(c.x - 6.0, c.y), egui::pos2(c.x + 6.0, c.y)],
                    egui::Stroke::new(1.6_f32, ui.visuals().text_color()),
                );
            }
            if resp.clicked() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
            resp.clone().on_hover_text("Minimize");
            // wordmark (left of the caption buttons)
            ui.label(
                RichText::new("BetterWinRAR")
                    .strong()
                    .color(ui.visuals().selection.bg_fill),
            );
        });
    }

    /// Invisible resize strips on the window edges (frameless window).
    fn window_resize_handles(&self, ctx: &egui::Context) {
        if self.video_fullscreen {
            return;
        }
        let screen = ctx.screen_rect();
        let t = 6.0f32;
        let c = 14.0f32;
        use egui::viewport::ResizeDirection as RD;
        let strips: [(egui::Rect, RD, egui::CursorIcon); 8] = [
            (egui::Rect::from_min_max(egui::pos2(screen.left(), screen.top()), egui::pos2(screen.right(), screen.top() + t)), RD::North, egui::CursorIcon::ResizeVertical),
            (egui::Rect::from_min_max(egui::pos2(screen.left(), screen.bottom() - t), egui::pos2(screen.right(), screen.bottom())), RD::South, egui::CursorIcon::ResizeVertical),
            (egui::Rect::from_min_max(egui::pos2(screen.left(), screen.top()), egui::pos2(screen.left() + t, screen.bottom())), RD::West, egui::CursorIcon::ResizeHorizontal),
            (egui::Rect::from_min_max(egui::pos2(screen.right() - t, screen.top()), egui::pos2(screen.right(), screen.bottom())), RD::East, egui::CursorIcon::ResizeHorizontal),
            (egui::Rect::from_min_max(screen.min, egui::pos2(screen.left() + c, screen.top() + c)), RD::NorthWest, egui::CursorIcon::ResizeNwSe),
            (egui::Rect::from_min_max(egui::pos2(screen.right() - c, screen.top()), egui::pos2(screen.right(), screen.top() + c)), RD::NorthEast, egui::CursorIcon::ResizeNeSw),
            (egui::Rect::from_min_max(egui::pos2(screen.left(), screen.bottom() - c), egui::pos2(screen.left() + c, screen.bottom())), RD::SouthWest, egui::CursorIcon::ResizeNeSw),
            (egui::Rect::from_min_max(egui::pos2(screen.right() - c, screen.bottom() - c), screen.max), RD::SouthEast, egui::CursorIcon::ResizeNwSe),
        ];
        egui::Area::new(egui::Id::new("window_resize_handles"))
            .fixed_pos(screen.min)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                for (i, (rect, dir, cursor)) in strips.iter().enumerate() {
                    let resp = ui.interact(
                        *rect,
                        egui::Id::new(("win_resize", i)),
                        egui::Sense::click_and_drag(),
                    );
                    if resp.hovered() {
                        ctx.set_cursor_icon(*cursor);
                    }
                    if resp.drag_started() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(*dir));
                    }
                }
            });
    }

    fn show_top_bar(&mut self, ctx: &egui::Context) {
        let has_archive = self.archive_path.is_some();
        let is_zip = self
            .archive_path
            .as_deref()
            .map(|p| detect_kind(p) == ArchiveKind::Zip)
            .unwrap_or(false);
        let kind = self.archive_path.as_deref().map(detect_kind);
        let can_delete = has_archive
            && !self.selected.is_empty()
            && matches!(
                kind,
                Some(ArchiveKind::Zip)
                    | Some(ArchiveKind::SevenZ)
                    | Some(ArchiveKind::Tar)
                    | Some(ArchiveKind::TarGz)
                    | Some(ArchiveKind::TarBz2)
                    | Some(ArchiveKind::TarXz)
                    | Some(ArchiveKind::TarZst)
            );
        egui::TopBottomPanel::top("top_bar").show(ctx, |ui| {
            // ---- menu bar (WinRAR layout) ----
            ui.horizontal(|ui| {
                // app icon (top-left of the custom title bar; folder glyph fallback)
                if let Some(tex) = &self.app_icon {
                    let (rect, resp) = ui.allocate_exact_size(
                        egui::vec2(24.0, 24.0),
                        egui::Sense::hover(),
                    );
                    ui.painter().image(
                        tex.id(),
                        rect,
                        egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                    resp.on_hover_text("BetterWinRAR");
                } else {
                    let (icon_rect, _) = ui.allocate_exact_size(
                        egui::vec2(22.0, 20.0),
                        egui::Sense::hover(),
                    );
                    let painter = ui.painter();
                    let folder_c = Color32::from_rgb(240, 190, 60);
                    painter.rect_filled(
                        egui::Rect::from_min_size(
                            egui::pos2(icon_rect.left() + 2.0, icon_rect.top() + 4.0),
                            egui::vec2(9.0, 5.0),
                        ),
                        egui::Rounding::same(1.0),
                        folder_c,
                    );
                    let fr = egui::Rect::from_min_size(
                        egui::pos2(icon_rect.left() + 2.0, icon_rect.top() + 7.0),
                        egui::vec2(18.0, 12.0),
                    );
                    painter.rect_filled(fr, egui::Rounding::same(1.5), folder_c);
                    painter.rect_stroke(
                        fr,
                        egui::Rounding::same(1.5),
                        egui::Stroke::new(1.0_f32, Color32::from_rgba_premultiplied(120, 90, 20, 190)),
                    );
                }
                ui.add_space(4.0);
                ui.menu_button(RichText::new("File").strong(), |ui| {
                    if menu_item(ui, true, Some(ToolbarIcon::View), "Open archive...", "Ctrl+O") {
                        ui.close_menu();
                        if let Some(p) = self.pick_archive() {
                            self.open_archive_job(p, None);
                        }
                    }
                    if menu_item(ui, true, Some(ToolbarIcon::Add), "New archive from files...", "") {
                        ui.close_menu();
                        self.open_create_dialog(Vec::new(), false);
                    }
                    if menu_item(ui, has_archive, Some(ToolbarIcon::Delete), "Close archive", "") {
                        ui.close_menu();
                        self.close_archive();
                    }
                    ui.separator();
                    ui.label(RichText::new("Recent archives").small().color(ui.visuals().weak_text_color()));
                    let recent = self.settings.recent.clone();
                    if recent.is_empty() {
                        ui.label("  (none yet)");
                    }
                    for r in &recent {
                        let p = PathBuf::from(r);
                        let label = p
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_else(|| r.clone());
                        if ui.button(label).on_hover_text(r.as_str()).clicked() {
                            ui.close_menu();
                            self.open_archive_job(p, None);
                        }
                    }
                    ui.separator();
                    if menu_item(ui, true, None, "Exit", "") {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });
                ui.menu_button(RichText::new("Commands").strong(), |ui| {
                    if menu_item(ui, has_archive, Some(ToolbarIcon::Extract), "Extract To...", "Ctrl+E") {
                        ui.close_menu();
                        self.prepare_extract_to_dialog();
                    }
                    if menu_item(ui, has_archive, Some(ToolbarIcon::Extract), "Extract here", "") {
                        ui.close_menu();
                        let sel = if self.selected.is_empty() { None } else { Some(self.selected_names()) };
                        self.extract_here(sel);
                    }
                    if menu_item(ui, has_archive, Some(ToolbarIcon::Test), "Test archive", "") {
                        ui.close_menu();
                        self.request_test();
                    }
                    if menu_item(ui, has_archive && !self.selected.is_empty(), Some(ToolbarIcon::View), "View selected file", "") {
                        ui.close_menu();
                        if let Some(&idx) = self.selected.iter().min() {
                            self.open_entry_by_index(idx);
                        }
                    }
                    if menu_item(ui, can_delete, Some(ToolbarIcon::Delete), "Delete selected entries...", "") {
                        ui.close_menu();
                        self.open_delete_dialog();
                    }
                    ui.separator();
                    if menu_item(ui, is_zip, Some(ToolbarIcon::Add), "Add files to ZIP...", "") {
                        ui.close_menu();
                        self.open_create_dialog(Vec::new(), true);
                    }
                    if menu_item(ui, true, Some(ToolbarIcon::Add), "New archive... (Add)", "") {
                        ui.close_menu();
                        self.open_create_dialog(Vec::new(), false);
                    }
                    ui.separator();
                    if menu_item(ui, has_archive, Some(ToolbarIcon::Wizard), "Convert archives...", "") {
                        ui.close_menu();
                        self.prepare_convert_dialog();
                    }
                    if menu_item(ui, has_archive, None, "Split archive into volumes...", "") {
                        ui.close_menu();
                        if let Some(p) = &self.archive_path {
                            self.split_source = p.to_string_lossy().to_string();
                        }
                        self.show_split = true;
                    }
                    if menu_item(ui, true, None, "Join split parts...", "") {
                        ui.close_menu();
                        self.show_join = true;
                    }
                });
                ui.menu_button(RichText::new("Tools").strong(), |ui| {
                    if menu_item(ui, true, None, "Hash a file (SHA-256 / MD5)...", "") {
                        ui.close_menu();
                        self.show_hash = true;
                    }
                    if menu_item(ui, has_archive, None, "Hash this archive file", "") {
                        ui.close_menu();
                        if let Some(p) = self.archive_path.clone() {
                            self.start_hash(p);
                        }
                    }
                    if menu_item(ui, true, None, "Split a file into volumes...", "") {
                        ui.close_menu();
                        self.show_split = true;
                    }
                    ui.separator();
                    if menu_item(ui, true, None, "Install Explorer right-click menu...", "") {
                        ui.close_menu();
                        self.install_explorer_menu();
                    }
                    if menu_item(ui, true, None, "Settings...", "") {
                        ui.close_menu();
                        self.show_settings = true;
                    }
                });
                ui.menu_button(RichText::new("Favorites").strong(), |ui| {
                    let favorites = self.settings.favorites.clone();
                    if favorites.is_empty() {
                        ui.label("No favorites yet. Open an archive, then use the item below.");
                    }
                    for f in &favorites {
                        let p = PathBuf::from(f);
                        let label = p
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_else(|| f.clone());
                        if ui.button(label).on_hover_text(f.as_str()).clicked() {
                            ui.close_menu();
                            self.open_archive_job(p, None);
                        }
                    }
                    ui.separator();
                    let is_fav = self
                        .archive_path
                        .as_ref()
                        .map(|p| self.settings.favorites.iter().any(|f| Path::new(f) == p))
                        .unwrap_or(false);
                    let fav_label = if is_fav {
                        "Remove current archive from Favorites"
                    } else {
                        "Add current archive to Favorites"
                    };
                    if menu_item(ui, has_archive, Some(ToolbarIcon::Wizard), fav_label, "") {
                        ui.close_menu();
                        self.toggle_favorite_current();
                    }
                });
                ui.menu_button(RichText::new("Options").strong(), |ui| {
                    if ui.checkbox(&mut self.extract_smart, "Smart extraction").changed() {
                        self.sync_settings_from_ui();
                    }
                    if ui.checkbox(&mut self.extract_open_after, "Open folder after extraction").changed() {
                        self.sync_settings_from_ui();
                    }
                    if ui.checkbox(&mut self.settings.auto_expand_folders, "Expand folders when opening an archive").changed() {
                        self.save_settings();
                    }
                    if ui.checkbox(&mut self.settings.preview_image, "Hover preview: images").changed() {
                        self.on_preview_toggled(PreviewKind::Image);
                    }
                    if ui.checkbox(&mut self.settings.preview_video, "Hover preview: videos").changed() {
                        self.on_preview_toggled(PreviewKind::Video);
                    }
                    if ui.checkbox(&mut self.settings.preview_audio, "Hover preview: audio").changed() {
                        self.on_preview_toggled(PreviewKind::Audio);
                    }
                    ui.separator();
                    if menu_item(ui, true, None, "Settings...", "") {
                        ui.close_menu();
                        self.show_settings = true;
                    }
                    ui.separator();
                    match &self.engine {
                        Some(e) => {
                            ui.label(format!("7-Zip engine: {}", e.display()));
                        }
                        None => {
                            ui.label("7-Zip engine: not found (RAR needs it)");
                            if menu_item(ui, true, None, "Install 7-Zip engine...", "") {
                                ui.close_menu();
                                self.engine_prompt_error = None;
                                self.show_engine_prompt = true;
                            }
                        }
                    }
                    if menu_item(ui, true, Some(ToolbarIcon::Find), "Re-detect 7-Zip engine", "") {
                        ui.close_menu();
                        self.engine = find_external_engine();
                        self.status = match &self.engine {
                            Some(e) => format!("7-Zip engine found: {}", e.display()),
                            None => "7-Zip engine not found. Install 7-Zip or put 7z.exe next to BetterWinRAR.exe.".into(),
                        };
                    }
                });
                ui.menu_button(RichText::new("Help").strong(), |ui| {
                    if menu_item(ui, true, None, "Check for updates...", "") {
                        ui.close_menu();
                        self.show_about = true;
                        self.check_for_updates(true);
                    }
                    if menu_item(ui, true, Some(ToolbarIcon::Info), "About BetterWinRAR", "") {
                        ui.close_menu();
                        self.show_about = true;
                    }
                    if menu_item(ui, true, Some(ToolbarIcon::Find), "Keyboard shortcuts", "") {
                        ui.close_menu();
                        self.show_about = true;
                    }
                });
                // drag region: middle of the custom title bar (drag to move,
                // double-click to maximize/restore)
                let drag_w = (ui.available_width() - 330.0).max(60.0);
                let (drag_rect, drag_resp) = ui.allocate_exact_size(
                    egui::vec2(drag_w, 32.0),
                    egui::Sense::click_and_drag(),
                );
                if drag_resp.drag_started() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }
                if drag_resp.double_clicked() {
                    let maxed = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maxed));
                }
                {
                    let painter = ui.painter();
                    let c = drag_rect.center();
                    let col = ui.visuals().weak_text_color();
                    for i in -1i32..=1 {
                        painter.circle_filled(egui::pos2(c.x + i as f32 * 14.0, c.y), 2.0, col);
                    }
                }
                // wordmark + window caption buttons (top-right)
                self.caption_buttons(ui, ctx);
            });

            ui.separator();

            // ---- primary toolbar: one clean row (Open / Extract / Create / Test) ----
            ui.horizontal(|ui| {
                let primary = |ui: &mut egui::Ui, label: &str, enabled: bool, accent: bool, tip: &str| -> bool {
                    let text = if accent {
                        RichText::new(label).strong().color(Color32::WHITE)
                    } else {
                        RichText::new(label).strong()
                    };
                    let btn = egui::Button::new(text);
                    let btn = if accent && enabled {
                        let fill = ui.visuals().selection.bg_fill;
                        btn.fill(fill).stroke(egui::Stroke::new(1.0_f32, fill))
                    } else {
                        btn
                    };
                    ui.add_enabled(enabled, btn).on_hover_text(tip).clicked()
                };
                if primary(ui, "Open", true, false, "Open an archive (Ctrl+O)") {
                    if let Some(pp) = self.pick_archive() {
                        self.open_archive_job(pp, None);
                    }
                }
                if primary(ui, "Extract", has_archive, true, "Extract to a chosen folder (Ctrl+E)") {
                    self.prepare_extract_to_dialog();
                }
                if primary(ui, "Create", true, false, "Create a new archive from files") {
                    if let Some(files) = rfd::FileDialog::new().set_title("Files to compress").pick_files() {
                        self.open_create_dialog(files, false);
                    }
                }
                if primary(ui, "Test", has_archive, false, "Verify archive integrity (writes nothing)") {
                    self.request_test();
                }
                ui.separator();
                if ui
                    .add_enabled(has_archive && !self.selected.is_empty(), egui::Button::new("View"))
                    .on_hover_text("Open the selected file (extracts to temp)")
                    .clicked()
                {
                    if let Some(&idx) = self.selected.iter().min() {
                        self.open_entry_by_index(idx);
                    }
                }
                if ui
                    .add_enabled(can_delete, egui::Button::new("Delete"))
                    .on_hover_text("Delete selected entries from the archive")
                    .clicked()
                {
                    self.open_delete_dialog();
                }
                if ui
                    .add_enabled(has_archive, egui::Button::new("Find"))
                    .on_hover_text("Filter / find entries in this archive")
                    .clicked()
                {
                    self.find_focus_pending = true;
                }
                if ui.button("Wizard").on_hover_text("New archive wizard").clicked() {
                    self.open_create_dialog(Vec::new(), false);
                }
                if ui
                    .add_enabled(has_archive, egui::Button::new("Info"))
                    .on_hover_text("Archive information")
                    .clicked()
                {
                    self.show_info = true;
                }
                if ui
                    .add_enabled(is_zip, egui::Button::new("Comment"))
                    .on_hover_text(if is_zip {
                        "View / edit the ZIP archive comment"
                    } else {
                        "Comments are only supported for ZIP archives"
                    })
                    .clicked()
                {
                    self.open_comment_dialog();
                }
                // master hover-preview tick-box, pinned to the right end of the toolbar
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let mut all_on = self.settings.preview_image
                        && self.settings.preview_video
                        && self.settings.preview_audio;
                    if ui
                        .checkbox(&mut all_on, "Hover preview")
                        .on_hover_text("Show image / audio / video previews when hovering entries (per-kind toggles in Options)")
                        .changed()
                    {
                        self.settings.preview_image = all_on;
                        self.settings.preview_video = all_on;
                        self.settings.preview_audio = all_on;
                        self.save_settings();
                        if !all_on {
                            self.stop_audio();
                            self.clear_preview_display();
                        }
                    }
                });
            });

            ui.separator();

            // ---- address bar ----
            ui.horizontal(|ui| {
                if ui.button("...").on_hover_text("Browse for an archive").clicked() {
                    if let Some(p) = self.pick_archive() {
                        self.open_archive_job(p, None);
                    }
                }
                // Responsive widths: reserve room for Browse / Password /
                // Filter FIRST, then give the address field the rest.
                // (Previously the address took 60% up front with a 220px
                // floor, pushing Filter past the right edge - and out of
                // sight - whenever the window was narrowed.)
                let avail = ui.available_width();
                let password_w = if avail >= 780.0 { 110.0 } else { 84.0 };
                let filter_w = if avail >= 780.0 { 160.0 } else { 108.0 };
                let reserve = 84.0 + 28.0 + 66.0 + password_w + 28.0 + 48.0 + filter_w + 28.0;
                let addr_width = ((avail - reserve).max(150.0)).min((avail * 0.62).max(150.0));
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.address_text)
                        .desired_width(addr_width)
                        .hint_text("Archive path - type a path and press Enter, or drop an archive onto the window"),
                );
                if resp.has_focus() && ctx.input(|i| i.key_pressed(egui::Key::Enter)) {
                    let p = PathBuf::from(self.address_text.trim());
                    if is_archive_path(&p) {
                        self.current_password = None;
                        self.archive_password_input.clear();
                        self.open_archive_job(p, None);
                    } else if p.exists() {
                        self.status = format!("{} is not a supported archive file.", p.display());
                    } else if !self.address_text.trim().is_empty() {
                        self.status = format!("Path not found: {}", self.address_text.trim());
                    }
                    ctx.memory_mut(|m| m.surrender_focus(resp.id));
                }
                if ui.button("Browse...").clicked() {
                    if let Some(p) = self.pick_archive() {
                        self.open_archive_job(p, None);
                    }
                }
                ui.separator();
                ui.label("Password:");
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.archive_password_input)
                        .password(true)
                        .desired_width(password_w)
                        .hint_text("(if needed)"),
                );
                if resp.changed() {
                    self.current_password = if self.archive_password_input.is_empty() {
                        None
                    } else {
                        Some(self.archive_password_input.clone())
                    };
                    // A manually edited password unlocks every preview.
                    self.clear_preview_password_failures();
                }
                ui.separator();
                ui.label("Filter:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.filter)
                        .id_source("main_filter")
                        .desired_width(filter_w)
                        .hint_text("find entries"),
                );
                if !self.filter.is_empty() && ui.button("x").on_hover_text("Clear filter").clicked() {
                    self.filter.clear();
                }
            });

            // ---- archive tab strip (browser-style tabs) ----
            if self.tabs.len() > 1 || self.archive_path.is_some() {
                ui.horizontal(|ui| {
                    let tab_infos: Vec<(usize, Option<PathBuf>)> = self
                        .tabs
                        .iter()
                        .enumerate()
                        .map(|(i, t)| {
                            let p = if i == self.active_tab {
                                self.archive_path.clone()
                            } else {
                                t.archive_path.clone()
                            };
                            (i, p)
                        })
                        .collect();
                    let mut switch_to: Option<usize> = None;
                    let mut close_idx: Option<usize> = None;
                    for (idx, tp) in &tab_infos {
                        let idx = *idx;
                        let is_active = idx == self.active_tab;
                        let fname = tp
                            .as_ref()
                            .and_then(|pp| pp.file_name())
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_else(|| "New tab".into());
                        let display_name = if fname.chars().count() > 26 {
                            format!("{}…", fname.chars().take(25).collect::<String>())
                        } else {
                            fname.clone()
                        };
                        let fill = if is_active {
                            ui.visuals().selection.bg_fill
                        } else {
                            ui.visuals().widgets.inactive.bg_fill
                        };
                        let text_c = if is_active {
                            Color32::WHITE
                        } else {
                            ui.visuals().weak_text_color()
                        };
                        let mut this_clicked = false;
                        let mut this_close = false;
                        egui::Frame::none()
                            .fill(fill)
                            .rounding(egui::Rounding { nw: 5.0, ne: 5.0, sw: 0.0, se: 0.0 })
                            .stroke(egui::Stroke::new(
                                1.0_f32,
                                if is_active { fill } else { ui.visuals().widgets.noninteractive.bg_stroke.color },
                            ))
                            .inner_margin(egui::Margin::symmetric(8.0, 3.0))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    let (fr, _) = ui.allocate_exact_size(
                                        egui::vec2(16.0, 14.0),
                                        egui::Sense::hover(),
                                    );
                                    let painter = ui.painter();
                                    let folder_c = if is_active {
                                        Color32::from_rgb(255, 205, 80)
                                    } else {
                                        Color32::from_rgb(150, 150, 140)
                                    };
                                    painter.rect_filled(
                                        egui::Rect::from_min_size(
                                            egui::pos2(fr.left() + 1.0, fr.top() + 3.0),
                                            egui::vec2(7.0, 4.0),
                                        ),
                                        egui::Rounding::same(1.0),
                                        folder_c,
                                    );
                                    painter.rect_filled(
                                        egui::Rect::from_min_size(
                                            egui::pos2(fr.left() + 1.0, fr.top() + 5.0),
                                            egui::vec2(14.0, 9.0),
                                        ),
                                        egui::Rounding::same(1.0),
                                        folder_c,
                                    );
                                    let name_resp = ui.add(
                                        egui::Label::new(
                                            RichText::new(display_name.clone()).strong().color(text_c),
                                        )
                                        .sense(egui::Sense::click()),
                                    );
                                    if name_resp.clicked() {
                                        this_clicked = true;
                                    }
                                    match tp {
                                        Some(pp) => {
                                            name_resp.clone().on_hover_text(pp.display().to_string());
                                        }
                                        None => {
                                            name_resp.clone().on_hover_text("New tab - click + to open an archive");
                                        }
                                    }
                                    let x_resp = ui.add(
                                        egui::Label::new(RichText::new("x").strong().color(text_c))
                                            .sense(egui::Sense::click()),
                                    );
                                    if x_resp.clicked() {
                                        this_close = true;
                                    }
                                    x_resp.on_hover_text("Close tab");
                                });
                            });
                        if this_clicked {
                            switch_to = Some(idx);
                        }
                        if this_close {
                            close_idx = Some(idx);
                        }
                    }
                    if let Some(i) = close_idx {
                        self.close_tab(i);
                    } else if let Some(i) = switch_to {
                        self.switch_tab(i);
                    }
                    if ui.small_button("+").on_hover_text("Open a new tab").clicked() {
                        self.open_new_tab();
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let filter_active = !self.filter.is_empty();
                        if ui
                            .add_enabled(!filter_active, egui::Button::new("Expand all"))
                            .on_hover_text("Expand every folder in the tree")
                            .clicked()
                        {
                            self.expand_all();
                        }
                        if ui
                            .add_enabled(!filter_active, egui::Button::new("Collapse all"))
                            .on_hover_text("Collapse every folder in the tree")
                            .clicked()
                        {
                            self.collapse_all();
                        }
                    });
                });
            }
        });
    }

    fn prepare_extract_to_dialog(&mut self) {
        let Some(archive) = self.archive_path.clone() else { return };
        let parent = archive.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."));
        let stem = archive
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "extracted".into());
        // strip double extensions like .tar.gz / .part1.rar roughly
        let stem = stem.split(".part").next().unwrap_or(&stem).to_string();
        self.extract_dest = parent.join(stem).to_string_lossy().to_string();
        self.extract_smart = self.settings.smart_extract;
        self.extract_open_after = self.settings.open_after_extract;
        self.show_extract_to = true;
    }

    fn prepare_convert_dialog(&mut self) {
        let Some(archive) = self.archive_path.clone() else { return };
        let parent = archive.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."));
        let stem = archive
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "converted".into());
        self.convert_format = if detect_kind(&archive) == ArchiveKind::SevenZ {
            CreateFormat::Zip
        } else {
            CreateFormat::SevenZ
        };
        self.convert_dest = parent
            .join(format!("{stem}.{}", self.convert_format.extension()))
            .to_string_lossy()
            .to_string();
        self.convert_password.clear();
        self.show_convert = true;
    }

    fn show_bottom_bar(&mut self, ctx: &egui::Context) {
        // WinRAR-style status bar: message/selection info on the left,
        // engine + free-disk-space on the right.
        let stats_line = if self.archive_path.is_some() {
            let total_in = self.total_uncompressed(false);
            let sel_size = self.total_uncompressed(true);
            if self.selected.is_empty() {
                if self.filter.is_empty() {
                    format!("{} objects, {} uncompressed", self.entries.len(), format_bytes(total_in))
                } else {
                    format!(
                        "{} of {} objects shown, {} uncompressed",
                        self.visible_count(),
                        self.entries.len(),
                        format_bytes(total_in)
                    )
                }
            } else {
                format!(
                    "{} of {} selected ({}), {} uncompressed total",
                    self.selected.len(),
                    self.entries.len(),
                    format_bytes(sel_size),
                    format_bytes(total_in)
                )
            }
        } else {
            String::new()
        };
        let free_line = self
            .archive_path
            .as_ref()
            .and_then(|p| p.parent())
            .and_then(free_space)
            .map(|f| format!("Free: {}", format_bytes(f)))
            .unwrap_or_default();
        let engine_line = match &self.engine {
            Some(_) => "7z engine: found".to_string(),
            None => "7z engine: not found".to_string(),
        };

        egui::TopBottomPanel::bottom("bottom_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                if let Some(job) = &mut self.job {
                    let frac = if job.progress.total > 0 {
                        (job.progress.done as f32 / job.progress.total as f32).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let pct = if job.progress.total > 0 {
                        format!("{:.0}%", frac * 100.0)
                    } else {
                        String::new()
                    };
                    let eta = if job.speed_bps > 1.0 && job.progress.total > job.progress.done {
                        let remain = (job.progress.total - job.progress.done) as f64 / job.speed_bps;
                        format!(" - {}", fmt_eta(remain))
                    } else {
                        String::new()
                    };
                    ui.label(format!("{}: {}", job.label, job.progress.current));
                    ui.add(
                        egui::ProgressBar::new(frac)
                            .desired_width(300.0)
                            .text(format!("{pct} {}{eta}", format_bytes(job.progress.done))),
                    );
                    if job.speed_bps > 1.0 {
                        ui.label(format!("{}/s", format_bytes(job.speed_bps as u64)));
                    }
                    if ui.button("Cancel").clicked() {
                        job.cancel.store(true, Ordering::Relaxed);
                    }
                    let _ = job.started;
                } else {
                    let mut s = self.status.clone();
                    if s.chars().count() > 110 {
                        s = format!("{}...", s.chars().take(107).collect::<String>());
                    }
                    ui.label(s);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let weak = ui.visuals().weak_text_color();
                    if !free_line.is_empty() {
                        ui.label(RichText::new(&free_line).small().color(weak));
                    }
                    ui.label(RichText::new(&engine_line).small().color(weak));
                    if !stats_line.is_empty() {
                        ui.label(RichText::new(&stats_line).small().color(weak));
                    }
                });
            });
        });
    }

    fn show_central(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default().show(ctx, |ui| {
            if self.archive_path.is_none() {
                ui.vertical_centered(|ui| {
                    ui.add_space(crate::theme::SPACE_LG * 6.0);
                    ui.label(
                        RichText::new("No archive open")
                            .size(26.0)
                            .strong()
                            .color(ui.visuals().text_color()),
                    );
                    ui.add_space(crate::theme::SPACE_SM);
                    ui.label(
                        RichText::new("Drop an archive here or click Open")
                            .size(16.0)
                            .color(ui.visuals().weak_text_color()),
                    );
                    ui.add_space(crate::theme::SPACE_XS);
                    ui.label(
                        RichText::new("ZIP, 7z, TAR and more are supported. You can also drop files here to compress them.")
                            .small()
                            .color(ui.visuals().weak_text_color()),
                    );
                });
                return;
            }

            // archive table
            let area_rect = ui.available_rect_before_wrap();
        let entries_ref: &Vec<EntryInfo> = &self.entries;
            let tree_rows_ref: &Vec<TreeRow> = &self.tree_rows;
            let can_delete_ctx = matches!(
                self.archive_path.as_deref().map(detect_kind),
                Some(ArchiveKind::Zip)
                    | Some(ArchiveKind::SevenZ)
                    | Some(ArchiveKind::Tar)
                    | Some(ArchiveKind::TarGz)
                    | Some(ArchiveKind::TarBz2)
                    | Some(ArchiveKind::TarXz)
                    | Some(ArchiveKind::TarZst)
            );
            let selected_ref: &mut HashSet<usize> = &mut self.selected;
            let sort_col_ref: &mut SortCol = &mut self.sort_col;
            let sort_asc_ref: &mut bool = &mut self.sort_asc;
            let mut table_action: Option<TableAction> = None;
            let mut hover_candidate: Option<usize> = None;
            let mut pressed_on_row = false;
            let mut pressed_entry: Option<usize> = None;
            let mut row_rects: Vec<(usize, egui::Rect)> = Vec::new();
            let archive_parent = self
                .archive_path
                .as_ref()
                .and_then(|p| p.parent().map(|x| x.to_path_buf()))
                .unwrap_or_else(|| PathBuf::from("."));

            if tree_rows_ref.is_empty() {
                ui.vertical_centered(|ui| {
                    ui.add_space(60.0);
                    let filtered_out = !self.applied_filter.trim().is_empty();
                    let msg = if filtered_out {
                        format!("No entries match \"{}\"", self.applied_filter)
                    } else {
                        "This archive is empty".to_string()
                    };
                    ui.label(RichText::new(msg).size(16.0).color(ui.visuals().weak_text_color()));
                    ui.add_space(crate::theme::SPACE_XS);
                    ui.label(
                        RichText::new(if filtered_out {
                            "Clear the filter to see all entries."
                        } else {
                            "0 entries"
                        })
                        .small()
                        .color(ui.visuals().weak_text_color()),
                    );
                });
            } else {
            let tab_salt = self.tabs.get(self.active_tab).map(|t| t.id).unwrap_or(0);
            let table = TableBuilder::new(ui)
                .id_salt(tab_salt)
                .striped(true)
                .resizable(true)
                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                .column(Column::initial(440.0).range(180.0..=3000.0).at_least(180.0))
                .column(Column::initial(105.0).range(70.0..=280.0))
                .column(Column::initial(105.0).range(70.0..=280.0))
                .column(Column::initial(65.0).range(55.0..=170.0))
                .column(Column::initial(140.0).range(115.0..=360.0))
                .column(Column::initial(140.0).range(80.0..=360.0))
                .column(Column::initial(100.0).range(80.0..=280.0));

            table
                .header(crate::theme::HEADER_HEIGHT, |mut header| {
                    let arrow = |col: SortCol, cur: SortCol, asc: bool| -> String {
                        if col == cur {
                            if asc { "Name ^".replace("Name", "") } else { "v".into() }
                        } else {
                            String::new()
                        }
                        .replace("Name ", "")
                    };
                    let _ = arrow; // (arrow glyphs vary by font; sort state shown in text below)
                    let mut sort_btn = |ui: &mut egui::Ui, label: &str, col: SortCol| {
                        let active = *sort_col_ref == col;
                        let text = if active {
                            format!("{label} {}", if *sort_asc_ref { "(asc)" } else { "(desc)" })
                        } else {
                            label.to_string()
                        };
                        if ui.selectable_label(active, text).clicked() {
                            if *sort_col_ref == col {
                                *sort_asc_ref = !*sort_asc_ref;
                            } else {
                                *sort_col_ref = col;
                                *sort_asc_ref = true;
                            }
                        }
                    };
                    header.col(|ui| sort_btn(ui, "Name", SortCol::Name));
                    header.col(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            sort_btn(ui, "Size", SortCol::Size)
                        });
                    });
                    header.col(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            sort_btn(ui, "Packed size", SortCol::Packed)
                        });
                    });
                    header.col(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            sort_btn(ui, "Ratio", SortCol::Ratio)
                        });
                    });
                    header.col(|ui| sort_btn(ui, "Modified", SortCol::Modified));
                    header.col(|ui| sort_btn(ui, "Method", SortCol::Method));
                    header.col(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            sort_btn(ui, "CRC32", SortCol::Crc)
                        });
                    });
                })
                .body(|body| {
                    body.rows(crate::theme::ROW_HEIGHT, tree_rows_ref.len(), |mut row| {
                        let pos = row.index();
                        let Some(trow) = tree_rows_ref.get(pos) else { return };
                        let entry_opt = trow.entry_idx.and_then(|i| entries_ref.get(i));
                        let is_selected = trow
                            .entry_idx
                            .map(|i| selected_ref.contains(&i))
                            .unwrap_or(false);
                        let display = match entry_opt {
                            Some(e) => e.name.rsplit('/').next().unwrap_or(&e.name).to_string(),
                            None => trow.path.rsplit('/').next().unwrap_or(&trow.path).to_string(),
                        };
                        let (size_val, packed_val) = if trow.is_dir {
                            (trow.agg_size, trow.agg_packed)
                        } else if let Some(e) = entry_opt {
                            (e.size, e.packed)
                        } else {
                            (0, 0)
                        };

                        row.col(|ui| {
                            // full-width name cell with tree indent, connector
                            // lines, chevron, folder/file icon (TreeSize-style)
                            let (rect, resp) = ui.allocate_exact_size(
                                egui::vec2(ui.available_width(), 24.0),
                                egui::Sense::click(),
                            );
                            let text_c = ui.visuals().text_color();
                            let painter = ui.painter();
                            if is_selected {
                                painter.rect_filled(
                                    rect,
                                    egui::Rounding::same(0.0),
                                    ui.visuals().selection.bg_fill,
                                );
                            } else if resp.hovered() {
                                let mut c = ui.visuals().widgets.hovered.bg_fill;
                                c = Color32::from_rgba_premultiplied(c.r(), c.g(), c.b(), 110);
                                painter.rect_filled(rect, egui::Rounding::same(2.0), c);
                            }
                            let cy = rect.center().y;
                            let base_x = rect.left() + 6.0;
                            let unit = 18.0f32;
                            let line_col = dim_color(text_c, 95);
                            let line_stroke = egui::Stroke::new(1.0_f32, line_col);
                            for lvl in 0..trow.depth {
                                let x = base_x + (lvl as f32) * unit + 7.0;
                                painter.line_segment(
                                    [egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())],
                                    line_stroke,
                                );
                            }
                            if trow.depth > 0 {
                                let px = base_x + ((trow.depth - 1) as f32) * unit + 7.0;
                                let nx = base_x + (trow.depth as f32) * unit + 7.0;
                                painter.line_segment(
                                    [egui::pos2(px, cy), egui::pos2(nx - 4.0, cy)],
                                    line_stroke,
                                );
                            }
                            let indent_x = base_x + (trow.depth as f32) * unit;
                            if trow.has_children {
                                let cx = indent_x + 7.0;
                                let pts = if trow.collapsed {
                                    vec![
                                        egui::pos2(cx - 3.5, cy - 4.0),
                                        egui::pos2(cx - 3.5, cy + 4.0),
                                        egui::pos2(cx + 4.5, cy),
                                    ]
                                } else {
                                    vec![
                                        egui::pos2(cx - 4.0, cy - 3.5),
                                        egui::pos2(cx + 4.0, cy - 3.5),
                                        egui::pos2(cx, cy + 4.5),
                                    ]
                                };
                                painter.add(egui::Shape::convex_polygon(
                                    pts,
                                    dim_color(text_c, 210),
                                    egui::Stroke::NONE,
                                ));
                            }
                            let icon_x = indent_x + 16.0;
                            if trow.is_dir {
                                let folder_c = Color32::from_rgb(240, 190, 60);
                                painter.rect_filled(
                                    egui::Rect::from_min_size(
                                        egui::pos2(icon_x, cy - 8.0),
                                        egui::vec2(7.0, 4.0),
                                    ),
                                    egui::Rounding::same(1.0),
                                    folder_c,
                                );
                                let fr = egui::Rect::from_min_size(
                                    egui::pos2(icon_x, cy - 5.0),
                                    egui::vec2(15.0, 11.0),
                                );
                                painter.rect_filled(fr, egui::Rounding::same(1.5), folder_c);
                                painter.rect_stroke(
                                    fr,
                                    egui::Rounding::same(1.5),
                                    egui::Stroke::new(
                                        1.0_f32,
                                        Color32::from_rgba_premultiplied(120, 90, 20, 190),
                                    ),
                                );
                            } else {
                                let pr = egui::Rect::from_min_size(
                                    egui::pos2(icon_x + 2.0, cy - 7.0),
                                    egui::vec2(11.0, 14.0),
                                );
                                painter.rect_filled(
                                    pr,
                                    egui::Rounding::same(1.0),
                                    Color32::from_rgb(235, 235, 238),
                                );
                                let page_stroke = egui::Stroke::new(
                                    1.0_f32,
                                    Color32::from_rgba_premultiplied(110, 110, 125, 210),
                                );
                                painter.rect_stroke(pr, egui::Rounding::same(1.0), page_stroke);
                                painter.line_segment(
                                    [egui::pos2(pr.right() - 4.0, pr.top()), egui::pos2(pr.right() - 4.0, pr.top() + 4.0)],
                                    page_stroke,
                                );
                                painter.line_segment(
                                    [egui::pos2(pr.right() - 4.0, pr.top() + 4.0), egui::pos2(pr.right(), pr.top() + 4.0)],
                                    page_stroke,
                                );
                            }
                            painter.text(
                                egui::pos2(icon_x + 20.0, cy),
                                egui::Align2::LEFT_CENTER,
                                display.clone(),
                                egui::FontId::proportional(14.0),
                                if is_selected { Color32::WHITE } else { text_c },
                            );

                            if resp.is_pointer_button_down_on() {
                                pressed_on_row = true;
                                if let Some(ei) = trow.entry_idx {
                                    pressed_entry = Some(ei);
                                }
                            }
                            if let Some(ei) = trow.entry_idx {
                                row_rects.push((ei, rect));
                            }
                            if resp.clicked() {
                                if trow.is_dir {
                                    table_action = Some(TableAction::ToggleDir(trow.path.clone()));
                                    if let Some(ei) = trow.entry_idx {
                                        selected_ref.clear();
                                        selected_ref.insert(ei);
                                        self.selection_anchor = Some(ei);
                                    }
                                } else if let Some(ei) = trow.entry_idx {
                                    let mods = ui.input(|i| i.modifiers.clone());
                                    if mods.ctrl || mods.command {
                                        if selected_ref.contains(&ei) {
                                            selected_ref.remove(&ei);
                                        } else {
                                            selected_ref.insert(ei);
                                        }
                                    } else if mods.shift {
                                        let anchor_pos = self
                                            .selection_anchor
                                            .and_then(|ae| tree_rows_ref.iter().position(|r| r.entry_idx == Some(ae)));
                                        match anchor_pos {
                                            Some(ap) => {
                                                selected_ref.clear();
                                                let (lo, hi) = if ap <= pos { (ap, pos) } else { (pos, ap) };
                                                for r in &tree_rows_ref[lo..=hi] {
                                                    if let Some(ei2) = r.entry_idx {
                                                        selected_ref.insert(ei2);
                                                    }
                                                }
                                            }
                                            None => {
                                                selected_ref.clear();
                                                selected_ref.insert(ei);
                                            }
                                        }
                                    } else {
                                        selected_ref.clear();
                                        selected_ref.insert(ei);
                                    }
                                    self.selection_anchor = Some(ei);
                                }
                            }
                            if resp.double_clicked() {
                                if trow.is_dir {
                                    table_action = Some(TableAction::ToggleDir(trow.path.clone()));
                                } else if let Some(ei) = trow.entry_idx {
                                    table_action = Some(TableAction::OpenEntry(ei));
                                }
                            }
                            if resp.hovered() {
                                if let Some(ei) = trow.entry_idx {
                                    hover_candidate = Some(ei);
                                }
                            }
                            let entry_idx2 = trow.entry_idx;
                            let is_dir2 = trow.is_dir;
                            let trow_path = trow.path.clone();
                            let entry_name2 = entry_opt.map(|e| e.name.clone());
                            resp.context_menu(|ui| {
                                if is_dir2 {
                                    let toggle_label = if trow.collapsed { "Expand folder" } else { "Collapse folder" };
                                    if ui.button(toggle_label).clicked() {
                                        ui.close_menu();
                                        table_action = Some(TableAction::ToggleDir(trow_path.clone()));
                                    }
                                    // subtree entries (rows below with greater depth)
                                    let mut end = pos + 1;
                                    while end < tree_rows_ref.len() && tree_rows_ref[end].depth > trow.depth {
                                        end += 1;
                                    }
                                    let mut subtree_files: HashSet<String> = HashSet::new();
                                    let mut subtree_all: HashSet<String> = HashSet::new();
                                    for r in &tree_rows_ref[pos + 1..end] {
                                        if let Some(ei) = r.entry_idx {
                                            if let Some(e) = entries_ref.get(ei) {
                                                subtree_all.insert(e.name.clone());
                                                if !e.is_dir {
                                                    subtree_files.insert(e.name.clone());
                                                }
                                            }
                                        }
                                    }
                                    if ui.button("Extract folder here").clicked() {
                                        ui.close_menu();
                                        table_action = Some(TableAction::ExtractSelected {
                                            names: subtree_files,
                                            dest: archive_parent.clone(),
                                        });
                                    }
                                    if can_delete_ctx && ui.button("Delete folder entries...").clicked() {
                                        ui.close_menu();
                                        table_action = Some(TableAction::DeleteSelected(subtree_all));
                                    }
                                } else {
                                    let name2 = entry_name2.clone().unwrap_or_default();
                                    if ui.button("Open (extract to temp & open)").clicked() {
                                        ui.close_menu();
                                        if let Some(ei) = entry_idx2 {
                                            table_action = Some(TableAction::OpenEntry(ei));
                                        }
                                    }
                                    let names: HashSet<String> =
                                        if entry_idx2.map(|ei| selected_ref.contains(&ei)).unwrap_or(false) && selected_ref.len() > 1 {
                                            selected_ref
                                                .iter()
                                                .filter_map(|&i| entries_ref.get(i).map(|e| e.name.clone()))
                                                .collect()
                                        } else {
                                            let mut s = HashSet::new();
                                            s.insert(name2.clone());
                                            s
                                        };
                                    if ui.button("Extract selected here").clicked() {
                                        ui.close_menu();
                                        table_action = Some(TableAction::ExtractSelected {
                                            names: names.clone(),
                                            dest: archive_parent.clone(),
                                        });
                                    }
                                    if ui.button("Delete entries...").clicked() {
                                        ui.close_menu();
                                        table_action = Some(TableAction::DeleteSelected(names.clone()));
                                    }
                                    if ui.button("Copy name").clicked() {
                                        ui.close_menu();
                                        table_action = Some(TableAction::CopyName(name2.clone()));
                                    }
                                }
                            });
                        });
                        row.col(|ui| {
                            let num_c = if is_selected { Color32::WHITE } else { ui.visuals().text_color() };
                            let txt = if size_val > 0 || trow.is_dir {
                                if size_val == 0 && trow.is_dir { "-".to_string() } else { format_bytes(size_val) }
                            } else {
                                "-".to_string()
                            };
                            let (rect, _) = ui.allocate_exact_size(
                                egui::vec2(ui.available_width(), 24.0),
                                egui::Sense::hover(),
                            );
                            if is_selected {
                                ui.painter().rect_filled(rect, egui::Rounding::same(0.0), ui.visuals().selection.bg_fill);
                            }
                            ui.painter().text(
                                egui::pos2(rect.right() - 8.0, rect.center().y),
                                egui::Align2::RIGHT_CENTER,
                                txt,
                                egui::FontId::monospace(14.0),
                                num_c,
                            );
                        });
                        row.col(|ui| {
                            let num_c = if is_selected { Color32::WHITE } else { ui.visuals().text_color() };
                            let txt = if packed_val > 0 { format_bytes(packed_val) } else { "-".to_string() };
                            let (rect, _) = ui.allocate_exact_size(
                                egui::vec2(ui.available_width(), 24.0),
                                egui::Sense::hover(),
                            );
                            if is_selected {
                                ui.painter().rect_filled(rect, egui::Rounding::same(0.0), ui.visuals().selection.bg_fill);
                            }
                            ui.painter().text(
                                egui::pos2(rect.right() - 8.0, rect.center().y),
                                egui::Align2::RIGHT_CENTER,
                                txt,
                                egui::FontId::monospace(14.0),
                                num_c,
                            );
                        });
                        row.col(|ui| {
                            let num_c = if is_selected { Color32::WHITE } else { ui.visuals().text_color() };
                            let txt = if size_val > 0 && packed_val > 0 {
                                format!("{:.0}%", packed_val as f64 * 100.0 / size_val as f64)
                            } else {
                                "-".to_string()
                            };
                            let (rect, _) = ui.allocate_exact_size(
                                egui::vec2(ui.available_width(), 24.0),
                                egui::Sense::hover(),
                            );
                            if is_selected {
                                ui.painter().rect_filled(rect, egui::Rounding::same(0.0), ui.visuals().selection.bg_fill);
                            }
                            ui.painter().text(
                                egui::pos2(rect.right() - 8.0, rect.center().y),
                                egui::Align2::RIGHT_CENTER,
                                txt,
                                egui::FontId::monospace(14.0),
                                num_c,
                            );
                        });
                        row.col(|ui| {
                            let num_c = if is_selected { Color32::WHITE } else { ui.visuals().text_color() };
                            let txt = entry_opt
                                .and_then(|e| e.modified)
                                .map(format_epoch)
                                .unwrap_or_else(|| "-".into());
                            let (rect, _) = ui.allocate_exact_size(
                                egui::vec2(ui.available_width(), 24.0),
                                egui::Sense::hover(),
                            );
                            if is_selected {
                                ui.painter().rect_filled(rect, egui::Rounding::same(0.0), ui.visuals().selection.bg_fill);
                            }
                            ui.painter().text(
                                egui::pos2(rect.left() + 8.0, rect.center().y),
                                egui::Align2::LEFT_CENTER,
                                txt,
                                egui::FontId::monospace(14.0),
                                num_c,
                            );
                        });
                        row.col(|ui| {
                            let num_c = if is_selected { Color32::WHITE } else { ui.visuals().text_color() };
                            let m = match entry_opt {
                                Some(e) if !e.method.is_empty() => {
                                    if e.encrypted {
                                        format!("{} [locked]", e.method)
                                    } else {
                                        e.method.clone()
                                    }
                                }
                                _ => "-".to_string(),
                            };
                            let (rect, _) = ui.allocate_exact_size(
                                egui::vec2(ui.available_width(), 24.0),
                                egui::Sense::hover(),
                            );
                            if is_selected {
                                ui.painter().rect_filled(rect, egui::Rounding::same(0.0), ui.visuals().selection.bg_fill);
                            }
                            ui.painter().text(
                                egui::pos2(rect.left() + 8.0, rect.center().y),
                                egui::Align2::LEFT_CENTER,
                                m,
                                egui::FontId::proportional(14.0),
                                num_c,
                            );
                        });
                        row.col(|ui| {
                            let num_c = if is_selected { Color32::WHITE } else { ui.visuals().text_color() };
                            let txt = match entry_opt.and_then(|e| e.crc) {
                                Some(crc) => format!("{crc:08X}"),
                                None => "-".to_string(),
                            };
                            let (rect, _) = ui.allocate_exact_size(
                                egui::vec2(ui.available_width(), 24.0),
                                egui::Sense::hover(),
                            );
                            if is_selected {
                                ui.painter().rect_filled(rect, egui::Rounding::same(0.0), ui.visuals().selection.bg_fill);
                            }
                            ui.painter().text(
                                egui::pos2(rect.right() - 8.0, rect.center().y),
                                egui::Align2::RIGHT_CENTER,
                                txt,
                                egui::FontId::monospace(14.0),
                                num_c,
                            );
                        });
                    });
                });

            }
            // handle table actions now that closures are dropped
            match table_action {
                Some(TableAction::ToggleDir(path)) => {
                    if self.collapsed_paths.contains(&path) {
                        self.collapsed_paths.remove(&path);
                    } else {
                        self.collapsed_paths.insert(path);
                    }
                    self.build_tree_rows();
                }
                Some(TableAction::OpenEntry(idx)) => self.open_entry_by_index(idx),
                Some(TableAction::ExtractSelected { names, dest }) => {
                    let smart = self.extract_smart;
                    self.request_extract(dest, smart, false, Some(names), false);
                }
                Some(TableAction::DeleteSelected(names)) => {
                    self.open_delete_dialog_names(names);
                }
                Some(TableAction::CopyName(name)) => {
                    ctx.copy_text(name);
                }
                None => {}
            }

            // Hover preview: temp-extract + decode after ~150ms dwell. The
            // preview stays pinned while the pointer is inside it (or
            // travelling toward it within a short grace window) so its
            // Play/Pause/Play-video buttons can actually be clicked.
            let pointer_pos = ctx.input(|i| i.pointer.hover_pos());
            let over_preview = pointer_pos
                .zip(self.preview_overlay_rect)
                .map(|(p, r)| r.contains(p))
                .unwrap_or(false)
                || self.video_fullscreen;
            // Near the card = plausibly travelling into it (keep the long
            // grace); far away on blank list area = user has moved on, so
            // dismiss promptly instead of lingering ~700ms.
            let near_preview = match (pointer_pos, self.preview_overlay_rect) {
                (Some(p), Some(r)) => {
                    let dx = if p.x < r.left() { r.left() - p.x } else if p.x > r.right() { p.x - r.right() } else { 0.0 };
                    let dy = if p.y < r.top() { r.top() - p.y } else if p.y > r.bottom() { p.y - r.bottom() } else { 0.0 };
                    (dx * dx + dy * dy).sqrt() <= 160.0
                }
                _ => false,
            };
            let pointer_outside = pointer_pos
                .map(|p| !ctx.screen_rect().contains(p) || p.y <= ctx.screen_rect().top() + 1.0)
                .unwrap_or(true);
            if over_preview
                || self.video_pinned
                || (pointer_outside
                    && self.preview_keep_until.map(|t| Instant::now() < t).unwrap_or(false))
            {
                // Second clause: right after leaving fullscreen the cursor
                // may sit over the native title bar, where egui reports no
                // hover position at all - don't dismiss the preview for
                // that during the short keep-alive window.
                self.preview_last_seen = Instant::now();
            } else {
                match hover_candidate {
                    Some(idx) => {
                        if self.preview_hover_entry != Some(idx) {
                            let traversing = self.preview_source_idx.is_some()
                                && near_preview
                                && self.preview_last_seen.elapsed() < Duration::from_millis(700);
                            if !traversing {
                                ole_log(&format!("clear via hover-switch idx={idx} pointer={pointer_pos:?} near={near_preview}"));
                                self.preview_hover_entry = Some(idx);
                                self.hover_since = Instant::now();
                                self.clear_preview_display();
                            }
                        } else {
                            if self.preview_source_idx == Some(idx) {
                                self.preview_last_seen = Instant::now();
                            }
                            if self.hover_since.elapsed() >= Duration::from_millis(150) {
                                self.start_preview(ctx, idx);
                            }
                        }
                    }
                    None => {
                        self.preview_hover_entry = None;
                        self.preview_closed_for = None;
                        // A preview that is still loading gets a long
                        // grace: the user may be dealing with a password
                        // dialog or a slow external extraction right now,
                        // and must not lose the card before it arrives.
                        let grace_ms = if self.preview_state == PreviewState::Loading {
                            5000
                        } else if near_preview {
                            700
                        } else {
                            180
                        };
                        if self.preview_last_seen.elapsed() >= Duration::from_millis(grace_ms) {
                            ole_log(&format!("clear via hover-none grace={grace_ms} pointer={pointer_pos:?} rect={:?}", self.preview_overlay_rect));
                            self.clear_preview_display();
                        }
                    }
                }
            }
            // ---- rubber-band selection + drag-out to Explorer ----
            let primary_pressed = ctx.input(|i| {
                i.events.iter().any(|e| {
                    matches!(e, egui::Event::PointerButton { button: egui::PointerButton::Primary, pressed: true, .. })
                })
            });
            let primary_down = ctx.input(|i| i.pointer.primary_down());
            if primary_pressed && self.drag_out_press_pos.is_none() && self.drag_select_start.is_none() {
                if pressed_on_row {
                    if let (Some(p), Some(ei)) = (pointer_pos, pressed_entry) {
                        self.drag_out_press_pos = Some(p);
                        self.drag_out_press_entry = Some(ei);
                        self.drag_out_started = false;
                        self.drag_out_ready = false;
                        self.drag_out_paths.clear();
                        self.drag_out_rx = None;
                        self.drag_out_last_ptr = Some(p);
                    }
                } else if let Some(p) = pointer_pos {
                    if area_rect.contains(p) {
                        // Clicking blank list area dismisses any pinned
                        // preview immediately (clicks inside the card are
                        // guarded by over_preview).
                        if !over_preview && !self.video_fullscreen {
                            ole_log(&format!("clear via blank-click pointer={pointer_pos:?}"));
                            self.clear_preview_display();
                        }
                        self.drag_select_start = Some(p);
                        self.drag_select_current = Some(p);
                    }
                }
            }
            if ctx.input(|i| i.key_pressed(egui::Key::Escape))
                && (self.drag_out_started || self.drag_select_start.is_some())
            {
                self.drag_out_press_pos = None;
                self.drag_out_press_entry = None;
                self.drag_out_started = false;
                self.drag_out_ready = false;
                self.drag_out_rx = None;
                self.drag_select_start = None;
                self.drag_select_current = None;
                self.status = "Drag cancelled.".into();
            }
            if self.drag_select_start.is_some() {
                if primary_down {
                    self.drag_select_current = pointer_pos;
                    if let (Some(a), Some(b)) = (self.drag_select_start, self.drag_select_current) {
                        let rect = egui::Rect::from_two_pos(a, b);
                        let painter = ui.painter();
                        painter.rect_filled(rect, egui::Rounding::same(0.0), Color32::from_rgba_premultiplied(80, 150, 255, 60));
                        painter.rect_stroke(rect, egui::Rounding::same(0.0), egui::Stroke::new(1.0_f32, Color32::from_rgb(80, 150, 255)));
                    }
                } else {
                    if let (Some(a), Some(b)) = (self.drag_select_start, self.drag_select_current.or(pointer_pos)) {
                        let rect = egui::Rect::from_two_pos(a, b);
                        let ctrl = ctx.input(|i| i.modifiers.ctrl || i.modifiers.command);
                        if !ctrl {
                            self.selected.clear();
                        }
                        for (ei, rrect) in &row_rects {
                            if rect.intersects(*rrect) {
                                self.selected.insert(*ei);
                            }
                        }
                        if let Some(&last) = self.selected.iter().max() {
                            self.selection_anchor = Some(last);
                        }
                    }
                    self.drag_select_start = None;
                    self.drag_select_current = None;
                }
            }
            if self.drag_out_press_pos.is_some() {
                if let Some(p) = pointer_pos.or_else(|| raw_pointer_pos(ctx)) {
                    self.drag_out_last_ptr = Some(p);
                }
                if !self.drag_out_started {
                    // Use the raw OS cursor position too: egui's hover_pos
                    // vanishes the moment the pointer leaves the window, so
                    // a fast flick could jump outside in one frame and
                    // never register the threshold at all.
                    let eff_pos = pointer_pos.or_else(|| raw_pointer_pos(ctx));
                    let over_threshold = match (self.drag_out_press_pos, eff_pos) {
                        (Some(a), Some(b)) => a.distance(b) > 5.0,
                        _ => false,
                    };
                    if primary_down && over_threshold {
                        if let Some(candidate) = self.drag_out_press_entry {
                            self.start_drag_out(candidate);
                        }
                    } else if !primary_down {
                        self.drag_out_press_pos = None;
                        self.drag_out_press_entry = None;
                    }
                } else if !primary_down && self.drag_out_ole_started {
                    // OLE drag already handled synchronously in poll_drag_out
                } else if !primary_down {
                    let outside = match raw_pointer_pos(ctx).or(pointer_pos) {
                        None => true,
                        Some(p) => !ctx.screen_rect().contains(p),
                    };
                    if outside && self.drag_out_ready && !self.drag_out_paths.is_empty() {
                        match set_clipboard_files(&self.drag_out_paths) {
                            Ok(()) => {
                                self.status = format!(
                                    "Copied {} file(s) - paste in Explorer (Ctrl+V) to extract them there.",
                                    self.drag_out_paths.len()
                                );
                            }
                            Err(e) => {
                                self.status = format!("Could not copy files to clipboard: {e}");
                            }
                        }
                    } else if outside {
                        // Released outside before extraction finished (fast
                        // flick): keep the session alive; poll_drag_out
                        // starts the OLE drop at the cursor as soon as the
                        // extraction completes.
                        self.drag_out_pending_drop = true;
                        self.status = "Extracting file(s) for drag-out...".into();
                        ole_log("drag_out released before ready -> pending drop");
                    } else {
                        self.status = "Drop outside the window to copy the file(s), then paste in Explorer (Ctrl+V).".into();
                    }
                    if !self.drag_out_pending_drop {
                        self.drag_out_started = false;
                        self.drag_out_ole_started = false;
                        self.drag_out_press_pos = None;
                        self.drag_out_press_entry = None;
                        self.drag_out_rx = None;
                        self.drag_out_ready = false;
                        self.drag_out_paths.clear();
                    }
                }
            }
        });
    }

    // -- dialogs ------------------------------------------------------------

    fn show_create_dialog(&mut self, ctx: &egui::Context) {
        if !self.show_create {
            return;
        }
        let mut open = self.show_create;
        let mut confirmed = false;
        let mut cancelled = false;
        let mut to_remove: Option<usize> = None;
        let mut add_files = false;
        let mut add_folder = false;
        let title = if self.create_add_mode {
            "Add files to this ZIP"
        } else {
            "New archive"
        };
        egui::Window::new(title)
            .open(&mut open)
            .resizable(false)
            .default_width(560.0)
            .show(ctx, |ui| {
                if self.create_add_mode {
                    ui.label("Files will be appended to the open ZIP (duplicates are skipped). For 7z/TAR use Convert instead.");
                    ui.separator();
                }
                ui.horizontal(|ui| {
                    if ui.button("Add files...").clicked() {
                        add_files = true;
                    }
                    if ui.button("Add folder...").clicked() {
                        add_folder = true;
                    }
                    ui.label(format!("{} item(s)", self.create_inputs.len()));
                });
                egui::ScrollArea::vertical().max_height(150.0).show(ui, |ui| {
                    let inputs = self.create_inputs.clone();
                    for (i, p) in inputs.iter().enumerate() {
                        ui.horizontal(|ui| {
                            if ui.small_button("x").clicked() {
                                to_remove = Some(i);
                            }
                            ui.label(p.display().to_string());
                        });
                    }
                    if inputs.is_empty() {
                        ui.label(RichText::new("No files yet — click Add files / Add folder, or drop files onto the window.").color(Color32::from_rgb(150, 160, 175)));
                    }
                });
                ui.separator();
                if !self.create_add_mode {
                    ui.horizontal(|ui| {
                        ui.label("Format:");
                        egui::ComboBox::from_id_salt("format_combo_create")
                            .selected_text(self.create_format.label())
                            .show_ui(ui, |ui| {
                                for f in CreateFormat::all() {
                                    ui.selectable_value(&mut self.create_format, f, f.label());
                                }
                            });
                        ui.label("Level:");
                        egui::ComboBox::from_id_salt("level_combo_create")
                            .selected_text(
                                LEVEL_PRESETS
                                    .iter()
                                    .find(|(_, v)| *v == self.create_level)
                                    .map(|(l, _)| *l)
                                    .unwrap_or("Normal"),
                            )
                            .show_ui(ui, |ui| {
                                for (label, v) in LEVEL_PRESETS {
                                    ui.selectable_value(&mut self.create_level, v, label);
                                }
                            });
                    });
                    ui.horizontal(|ui| {
                        ui.label("Save as:");
                        ui.add(egui::TextEdit::singleline(&mut self.create_dest).desired_width(330.0));
                        if ui.button("Browse...").clicked() {
                            let default_name = Path::new(&self.create_dest)
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_else(|| "archive.zip".into());
                            if let Some(p) = rfd::FileDialog::new()
                                .set_title("Save archive as")
                                .set_file_name(&default_name)
                                .save_file()
                            {
                                self.create_dest = p.to_string_lossy().to_string();
                                if let Some(f) = p.extension().and_then(|e| e.to_str()).and_then(CreateFormat::from_extension) {
                                    self.create_format = f;
                                }
                            }
                        }
                    });
                }
                ui.horizontal(|ui| {
                    ui.label("Password (AES-256, optional):");
                    ui.add(egui::TextEdit::singleline(&mut self.create_password).password(true).desired_width(160.0));
                });
                ui.horizontal(|ui| {
                    ui.label("Repeat password:");
                    ui.add(egui::TextEdit::singleline(&mut self.create_password2).password(true).desired_width(160.0));
                });
                if !self.create_password.is_empty() && self.create_password != self.create_password2 {
                    ui.label(RichText::new("Passwords do not match.").color(Color32::from_rgb(255, 110, 110)));
                }
                if matches!(self.create_format, CreateFormat::Tar | CreateFormat::TarGz | CreateFormat::TarBz2 | CreateFormat::TarXz | CreateFormat::TarZst)
                    && !self.create_password.is_empty()
                {
                    ui.label(RichText::new("Note: TAR has no encryption — the password will be ignored. Use ZIP or 7z for AES-256.").color(Color32::from_rgb(255, 190, 80)));
                }
                if !self.create_add_mode {
                    ui.horizontal(|ui| {
                        ui.label("Comment (ZIP):");
                        ui.add(egui::TextEdit::singleline(&mut self.create_comment).desired_width(260.0));
                    });
                    ui.horizontal(|ui| {
                        ui.label("Split into volumes:");
                        egui::ComboBox::from_id_salt("split_combo_create")
                            .selected_text(SPLIT_PRESETS[self.create_split_idx].0)
                            .show_ui(ui, |ui| {
                                for (i, (label, _)) in SPLIT_PRESETS.iter().enumerate() {
                                    ui.selectable_value(&mut self.create_split_idx, i, *label);
                                }
                            });
                    });
                    ui.label(RichText::new("Split parts are named archive.zip.001, .002, ... and can be rejoined with Tools > Join.").small().color(Color32::from_rgb(140, 150, 165)));
                }
                ui.separator();
                ui.horizontal(|ui| {
                    let can_create = !self.create_inputs.is_empty()
                        && (self.create_add_mode || !self.create_dest.trim().is_empty())
                        && self.create_password == self.create_password2;
                    if ui.add_enabled(can_create, egui::Button::new(if self.create_add_mode { "Add to ZIP" } else { "Create archive" })).clicked() {
                        confirmed = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancelled = true;
                    }
                });
            });
        self.show_create = open && !cancelled;
        if !open {
            return;
        }
        if let Some(i) = to_remove {
            if i < self.create_inputs.len() {
                self.create_inputs.remove(i);
            }
        }
        if add_files {
            if let Some(files) = rfd::FileDialog::new().set_title("Files to compress").pick_files() {
                self.create_inputs.extend(files);
            }
        }
        if add_folder {
            if let Some(dir) = rfd::FileDialog::new().set_title("Folder to compress").pick_folder() {
                self.create_inputs.push(dir);
            }
        }
        if confirmed {
            self.show_create = false;
            self.start_create();
        }
    }

    fn start_create(&mut self) {
        let inputs = self.create_inputs.clone();
        if inputs.is_empty() {
            self.status = "Add at least one file or folder first.".into();
            return;
        }
        let password = if self.create_password.is_empty() {
            None
        } else {
            Some(self.create_password.clone())
        };
        if self.create_add_mode {
            let Some(archive) = self.archive_path.clone() else { return };
            let opts = CreateOptions {
                format: CreateFormat::Zip,
                level: self.create_level,
                password,
                comment: String::new(),
            };
            self.spawn_job("Adding to ZIP", move |tx, cancel| {
                let txp = tx.clone();
                let mut prog = move |ev: ProgressEvent| {
                    let _ = txp.send(JobEvent::Progress(ev));
                };
                match add_to_zip(&archive, &inputs, &opts, &cancel, &mut prog) {
                    Ok(rep) => {
                        let _ = tx.send(JobEvent::Done {
                            summary: format!(
                                "Added {} files to {} ({}).",
                                rep.entries,
                                archive.display(),
                                format_bytes(rep.bytes_out)
                            ),
                            open_archive: None,
                            open_password: None,
                            refresh_current: true,
                        });
                    }
                    Err(e) => {
                        let _ = tx.send(JobEvent::Failed { message: e });
                    }
                }
            });
            return;
        }
        let dest = PathBuf::from(self.create_dest.trim());
        if dest.as_os_str().is_empty() {
            self.status = "Choose a destination file name first.".into();
            return;
        }
        let opts = CreateOptions {
            format: self.create_format,
            level: self.create_level,
            password: password.clone(),
            comment: self.create_comment.clone(),
        };
        let split_mb = SPLIT_PRESETS[self.create_split_idx].1;
        let open_pw = password.clone();
        self.spawn_job("Creating archive", move |tx, cancel| {
            let txp = tx.clone();
            let mut prog = move |ev: ProgressEvent| {
                let _ = txp.send(JobEvent::Progress(ev));
            };
            let result = create_archive(&inputs, &dest, &opts, &cancel, &mut prog);
            match result {
                Ok(rep) => {
                    let mut summary = format!(
                        "Created {} ({}, {} files in, {} out).",
                        dest.display(),
                        format_bytes(rep.bytes_out),
                        rep.entries,
                        format_bytes(rep.bytes_in)
                    );
                    if split_mb > 0 {
                        match split_file(&dest, split_mb * 1024 * 1024, &cancel, &mut prog) {
                            Ok(parts) => {
                                summary.push_str(&format!(
                                    " Split into {} part(s) of {} MB.",
                                    parts.len(),
                                    split_mb
                                ));
                            }
                            Err(e) => {
                                let _ = tx.send(JobEvent::Failed {
                                    message: format!("Archive created but split failed: {e}"),
                                });
                                return;
                            }
                        }
                    }
                    let _ = tx.send(JobEvent::Done {
                        summary,
                        open_archive: Some(dest),
                        open_password: open_pw,
                        refresh_current: false,
                    });
                }
                Err(e) => {
                    let _ = tx.send(JobEvent::Failed { message: e });
                }
            }
        });
        self.create_password.clear();
        self.create_password2.clear();
    }

    fn show_extract_to_dialog(&mut self, ctx: &egui::Context) {
        if !self.show_extract_to {
            return;
        }
        // disk-space warning computed live
        let dest_path = PathBuf::from(self.extract_dest.trim());
        let needed = self.total_uncompressed(false);
        let free = free_space(&dest_path);
        let low_space = match free {
            Some(f) => needed > 0 && f < needed + needed / 20,
            None => false,
        };
        let mut open = self.show_extract_to;
        let mut confirmed = false;
        let mut cancelled = false;
        egui::Window::new("Extract to")
            .open(&mut open)
            .resizable(false)
            .default_width(480.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Folder:");
                    ui.add(egui::TextEdit::singleline(&mut self.extract_dest).desired_width(300.0));
                    if ui.button("Browse...").clicked() {
                        if let Some(d) = rfd::FileDialog::new().set_title("Extract to folder").pick_folder() {
                            self.extract_dest = d.to_string_lossy().to_string();
                        }
                    }
                });
                if low_space {
                    if let Some(f) = free {
                        ui.label(
                            RichText::new(format!(
                                "Warning: this needs about {} but only {} is free here. Extraction may run out of space part-way.",
                                format_bytes(needed),
                                format_bytes(f)
                            ))
                            .color(Color32::from_rgb(255, 170, 80)),
                        );
                    }
                } else if needed > 0 {
                    ui.label(format!("Needs about {} of free space.", format_bytes(needed)));
                }
                ui.checkbox(&mut self.extract_smart, "Smart extraction (unwrap a single top folder)");
                ui.checkbox(&mut self.extract_open_after, "Open folder after extraction");
                ui.separator();
                ui.label("If a file already exists:");
                ui.radio_value(&mut self.overwrite_choice, OverwriteChoice::Ask, "Ask me");
                ui.radio_value(&mut self.overwrite_choice, OverwriteChoice::Overwrite, "Overwrite");
                ui.radio_value(&mut self.overwrite_choice, OverwriteChoice::Skip, "Skip existing files");
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Extract").clicked() {
                        confirmed = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancelled = true;
                    }
                });
            });
        self.show_extract_to = open && !cancelled;
        if confirmed {
            self.show_extract_to = false;
            self.sync_settings_from_ui();
            let dest = PathBuf::from(self.extract_dest.trim());
            let smart = self.extract_smart;
            let open_after = self.extract_open_after;
            self.request_extract(dest, smart, open_after, None, true);
        }
    }

    fn show_overwrite_dialog(&mut self, ctx: &egui::Context) {
        if !self.show_overwrite {
            return;
        }
        let conflicts = self.pending_extract.as_ref().map(|p| p.conflicts).unwrap_or(0);
        let mut open = self.show_overwrite;
        let mut action: Option<OverwritePolicy> = None;
        let mut cancelled = false;
        egui::Window::new("Files already exist")
            .open(&mut open)
            .resizable(false)
            .default_width(420.0)
            .show(ctx, |ui| {
                ui.label(format!("{conflicts} file(s) you are extracting already exist at the destination."));
                ui.label("What should BetterWinRAR do?");
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Overwrite all").clicked() {
                        action = Some(OverwritePolicy::Overwrite);
                    }
                    if ui.button("Skip existing").clicked() {
                        action = Some(OverwritePolicy::Skip);
                    }
                    if ui.button("Cancel").clicked() {
                        cancelled = true;
                    }
                });
            });
        self.show_overwrite = open && action.is_none() && !cancelled;
        if let Some(policy) = action {
            self.show_overwrite = false;
            if let Some(p) = self.pending_extract.take() {
                self.begin_extract(p.dest, p.smart, p.open_after, p.selected, true, Some(policy));
            }
        } else if cancelled || !open {
            self.pending_extract = None;
            self.show_overwrite = false;
        }
    }

    fn start_7zip_install(&mut self) {
        if self.engine_download_rx.is_some() {
            return;
        }
        self.engine_prompt_error = None;
        let (tx, rx) = mpsc::channel();
        self.engine_download_rx = Some(rx);
        self.status = "Downloading the 7-Zip installer...".into();
        ole_log("engine install: download thread started");
        std::thread::spawn(move || {
            let result = crate::explorer::download_7zip_installer();
            ole_log(&format!("engine install: download result: {result:?}"));
            let _ = tx.send(result);
        });
    }

    fn poll_engine_install(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.engine_download_rx {
            match rx.try_recv() {
                Ok(Ok(path)) => {
                    self.engine_download_rx = None;
                    ole_log(&format!("engine install: launching installer {path:?}"));
                    match crate::explorer::launch_installer(&path) {
                        Ok(()) => {
                            ole_log("engine install: launch ok");
                            self.status = "Running the 7-Zip installer - follow its wizard (Windows may ask for permission). BetterWinRAR will detect 7-Zip automatically when it finishes.".into();
                            self.engine_installer_launched_at = Some(Instant::now());
                            self.show_engine_prompt = false;
                        }
                        Err(e) => {
                            ole_log(&format!("engine install: launch FAILED: {e}"));
                            self.engine_prompt_error = Some(format!(
                                "The downloaded installer ({}) could not be started: {e}",
                                path.display()
                            ));
                            self.status = "Could not start the 7-Zip installer.".into();
                        }
                    }
                }
                Ok(Err(e)) => {
                    self.engine_download_rx = None;
                    ole_log(&format!("engine install: download error: {e}"));
                    self.engine_prompt_error = Some(e);
                    self.status = "7-Zip installer download failed.".into();
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.engine_download_rx = None;
                }
            }
        }
        if self.engine.is_none() {
            if let Some(t) = self.engine_installer_launched_at {
                if t.elapsed() >= Duration::from_millis(1000) {
                    self.engine_installer_launched_at = Some(Instant::now());
                    if let Some(engine) = find_external_engine() {
                        self.engine = Some(engine);
                        self.engine_installer_launched_at = None;
                        self.show_engine_prompt = false;
                        self.status = "7-Zip engine installed and detected - RAR and other formats are now fully supported.".into();
                    }
                }
            }
        }
        if self.engine_download_rx.is_some() || self.engine_installer_launched_at.is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    fn show_engine_prompt_dialog(&mut self, ctx: &egui::Context) {
        if !self.show_engine_prompt {
            return;
        }
        let mut open = self.show_engine_prompt;
        let mut install_clicked = false;
        let mut page_clicked = false;
        let mut later_clicked = false;
        let mut dont_ask_clicked = false;
        let downloading = self.engine_download_rx.is_some();
        egui::Window::new("Install 7-Zip engine?")
            .open(&mut open)
            .resizable(false)
            .default_width(460.0)
            .show(ctx, |ui| {
                ui.label("BetterWinRAR handles ZIP, 7z and TAR entirely on its own - no installs needed for those.");
                ui.label("For RAR, ISO, CAB/WIM, multi-volume and SFX archives it uses the free 7-Zip engine, which isn't installed on this PC yet.");
                if let Some(e) = &self.engine_prompt_error {
                    ui.colored_label(egui::Color32::from_rgb(255, 120, 110), e);
                }
                ui.separator();
                ui.horizontal(|ui| {
                    if downloading {
                        ui.spinner();
                        ui.label("Downloading the 7-Zip installer...");
                    } else if ui.button("Download and install 7-Zip").clicked() {
                        install_clicked = true;
                    }
                    if ui.button("Open 7-Zip download page").clicked() {
                        page_clicked = true;
                    }
                });
                ui.horizontal(|ui| {
                    if ui.button("Not now").clicked() {
                        later_clicked = true;
                    }
                    if ui.button("Don't ask again").clicked() {
                        dont_ask_clicked = true;
                    }
                });
                ui.label(RichText::new("This downloads the official installer from 7-zip.org. Prefer portable? Put a 7z.exe next to BetterWinRAR.exe instead, then Re-detect in the Options menu.").small().color(ui.visuals().weak_text_color()));
            });
        self.show_engine_prompt = open && !later_clicked && !dont_ask_clicked;
        if install_clicked {
            self.start_7zip_install();
        }
        if page_clicked {
            let _ = opener::open(crate::explorer::SEVENZIP_DOWNLOAD_PAGE);
        }
        if dont_ask_clicked {
            self.settings.engine_prompt_dismissed = true;
            self.save_settings();
        }
    }

    fn show_password_dialog(&mut self, ctx: &egui::Context) {
        if !self.show_password_prompt {
            return;
        }
        let mut open = self.show_password_prompt;
        let mut confirmed = false;
        let mut cancelled = false;
        egui::Window::new("Password required")
            .open(&mut open)
            .resizable(false)
            .default_width(380.0)
            .show(ctx, |ui| {
                ui.label("This archive needs a password. It is kept only for this session and never written to disk.");
                let te = ui.add(
                    egui::TextEdit::singleline(&mut self.password_input)
                        .password(true)
                        .desired_width(320.0)
                        .hint_text("Password"),
                );
                if te.lost_focus() && ctx.input(|i| i.key_pressed(egui::Key::Enter)) {
                    confirmed = true;
                }
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("OK").clicked() {
                        confirmed = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancelled = true;
                    }
                });
            });
        self.show_password_prompt = open && !cancelled;
        if confirmed {
            self.submit_password(ctx);
        } else if !open || cancelled {
            self.cancel_password_prompt();
        }
    }

    fn show_convert_dialog(&mut self, ctx: &egui::Context) {
        if !self.show_convert {
            return;
        }
        let mut open = self.show_convert;
        let mut confirmed = false;
        let mut cancelled = false;
        egui::Window::new("Convert archive format")
            .open(&mut open)
            .resizable(false)
            .default_width(500.0)
            .show(ctx, |ui| {
                ui.label("Extracts to a temp folder, then re-packs in the new format. RAR creation is not possible (proprietary format) — ZIP and 7z are offered instead.");
                ui.horizontal(|ui| {
                    ui.label("New format:");
                    egui::ComboBox::from_id_salt("convert_format_combo")
                        .selected_text(self.convert_format.label())
                        .show_ui(ui, |ui| {
                            for f in CreateFormat::all() {
                                ui.selectable_value(&mut self.convert_format, f, f.label());
                            }
                        });
                });
                ui.horizontal(|ui| {
                    ui.label("Save as:");
                    ui.add(egui::TextEdit::singleline(&mut self.convert_dest).desired_width(300.0));
                });
                ui.horizontal(|ui| {
                    ui.label("New password (optional, ZIP/7z AES-256):");
                    ui.add(egui::TextEdit::singleline(&mut self.convert_password).password(true).desired_width(180.0));
                });
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Convert").clicked() {
                        confirmed = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancelled = true;
                    }
                });
            });
        self.show_convert = open && !cancelled;
        if confirmed {
            self.show_convert = false;
            self.start_convert();
        }
    }

    fn start_convert(&mut self) {
        let Some(src) = self.archive_path.clone() else { return };
        // adjust extension to chosen format
        let mut dest = PathBuf::from(self.convert_dest.trim());
        let want_ext = self.convert_format.extension();
        let cur_ext = dest.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        if cur_ext != want_ext {
            dest = dest.with_extension(want_ext);
        }
        let opts = CreateOptions {
            format: self.convert_format,
            level: 5,
            password: if self.convert_password.is_empty() {
                None
            } else {
                Some(self.convert_password.clone())
            },
            comment: String::new(),
        };
        let src_pw = self.current_password.clone();
        let new_pw = opts.password.clone();
        self.spawn_job("Converting", move |tx, cancel| {
            let txp = tx.clone();
            let mut prog = move |ev: ProgressEvent| {
                let _ = txp.send(JobEvent::Progress(ev));
            };
            match convert_archive(&src, &dest, src_pw.as_deref(), &opts, &cancel, &mut prog) {
                Ok(rep) => {
                    let _ = tx.send(JobEvent::Done {
                        summary: format!(
                            "Converted to {} ({}, {} files).",
                            dest.display(),
                            format_bytes(rep.bytes_out),
                            rep.entries
                        ),
                        open_archive: Some(dest),
                        open_password: new_pw,
                        refresh_current: false,
                    });
                }
                Err(e) => {
                    let _ = tx.send(JobEvent::Failed { message: e });
                }
            }
        });
        self.convert_password.clear();
    }

    fn show_split_dialog(&mut self, ctx: &egui::Context) {
        if !self.show_split {
            return;
        }
        let mut open = self.show_split;
        let mut confirmed = false;
        let mut cancelled = false;
        egui::Window::new("Split file into volumes")
            .open(&mut open)
            .resizable(false)
            .default_width(480.0)
            .show(ctx, |ui| {
                ui.label("Splits a file into .001, .002, ... parts (WinRAR-style volumes). Rejoin them with Join split parts.");
                ui.horizontal(|ui| {
                    ui.label("File:");
                    ui.add(egui::TextEdit::singleline(&mut self.split_source).desired_width(300.0));
                    if ui.button("Browse...").clicked() {
                        if let Some(p) = rfd::FileDialog::new().set_title("File to split").pick_file() {
                            self.split_source = p.to_string_lossy().to_string();
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Part size:");
                    ui.add(egui::DragValue::new(&mut self.split_part_mb).range(1..=102400).suffix(" MB"));
                    for (label, mb) in [("100 MB", 100u64), ("700 MB", 700), ("1.44 GB", 1470), ("4.7 GB", 4810)] {
                        if ui.small_button(label).clicked() {
                            self.split_part_mb = mb;
                        }
                    }
                });
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Split").clicked() {
                        confirmed = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancelled = true;
                    }
                });
            });
        self.show_split = open && !cancelled;
        if confirmed {
            self.show_split = false;
            self.start_split();
        }
    }

    fn start_split(&mut self) {
        let src = PathBuf::from(self.split_source.trim());
        if !src.is_file() {
            self.status = format!("Split source not found: {}", src.display());
            return;
        }
        let part_size = self.split_part_mb.saturating_mul(1024 * 1024);
        self.spawn_job("Splitting", move |tx, cancel| {
            let txp = tx.clone();
            let mut prog = move |ev: ProgressEvent| {
                let _ = txp.send(JobEvent::Progress(ev));
            };
            match split_file(&src, part_size, &cancel, &mut prog) {
                Ok(parts) => {
                    let _ = tx.send(JobEvent::Done {
                        summary: format!(
                            "Split {} into {} part(s): {} ...",
                            src.display(),
                            parts.len(),
                            parts.first().map(|p| p.display().to_string()).unwrap_or_default()
                        ),
                        open_archive: None,
                        open_password: None,
                        refresh_current: false,
                    });
                }
                Err(e) => {
                    let _ = tx.send(JobEvent::Failed { message: e });
                }
            }
        });
    }

    fn show_join_dialog(&mut self, ctx: &egui::Context) {
        if !self.show_join {
            return;
        }
        let mut open = self.show_join;
        let mut confirmed = false;
        let mut cancelled = false;
        egui::Window::new("Join split parts")
            .open(&mut open)
            .resizable(false)
            .default_width(480.0)
            .show(ctx, |ui| {
                ui.label("Pick the first part (…zip.001). If a middle volume is missing, BetterWinRAR names exactly which file it needs.");
                ui.horizontal(|ui| {
                    ui.label("First part:");
                    let resp = ui.add(egui::TextEdit::singleline(&mut self.join_first).desired_width(280.0));
                    if resp.changed() {
                        let p = PathBuf::from(self.join_first.trim());
                        self.join_dest = joined_name(&p).to_string_lossy().to_string();
                    }
                    if ui.button("Browse...").clicked() {
                        if let Some(p) = rfd::FileDialog::new()
                            .set_title("First split part (.001)")
                            .add_filter("First part", &["001"])
                            .add_filter("All files", &["*"])
                            .pick_file()
                        {
                            self.join_first = p.to_string_lossy().to_string();
                            self.join_dest = joined_name(&p).to_string_lossy().to_string();
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Join into:");
                    ui.add(egui::TextEdit::singleline(&mut self.join_dest).desired_width(300.0));
                });
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Join").clicked() {
                        confirmed = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancelled = true;
                    }
                });
            });
        self.show_join = open && !cancelled;
        if confirmed {
            self.show_join = false;
            self.start_join();
        }
    }

    fn start_join(&mut self) {
        let first = PathBuf::from(self.join_first.trim());
        let dest = PathBuf::from(self.join_dest.trim());
        if !first.is_file() || dest.as_os_str().is_empty() {
            self.status = "Pick the first split part and a destination first.".into();
            return;
        }
        self.spawn_job("Joining parts", move |tx, cancel| {
            let txp = tx.clone();
            let mut prog = move |ev: ProgressEvent| {
                let _ = txp.send(JobEvent::Progress(ev));
            };
            match join_parts(&first, &dest, &cancel, &mut prog) {
                Ok(n) => {
                    let _ = tx.send(JobEvent::Done {
                        summary: format!("Joined parts into {} ({}).", dest.display(), format_bytes(n)),
                        open_archive: Some(dest),
                        open_password: None,
                        refresh_current: false,
                    });
                }
                Err(e) => {
                    let _ = tx.send(JobEvent::Failed { message: e });
                }
            }
        });
    }

    fn show_hash_dialog(&mut self, ctx: &egui::Context) {
        if !self.show_hash {
            return;
        }
        let mut open = self.show_hash;
        egui::Window::new("Hash a file — SHA-256 / MD5")
            .open(&mut open)
            .resizable(false)
            .default_width(540.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.hash_path).desired_width(340.0).hint_text("File path"));
                    if ui.button("Browse...").clicked() {
                        if let Some(p) = rfd::FileDialog::new().set_title("File to hash").pick_file() {
                            self.hash_path = p.to_string_lossy().to_string();
                        }
                    }
                    if ui.button("Hash").clicked() {
                        let p = PathBuf::from(self.hash_path.trim());
                        if p.is_file() {
                            self.start_hash(p);
                        } else {
                            self.status = format!("Hash: file not found: {}", p.display());
                        }
                    }
                });
                ui.separator();
                ui.label("Result (select and copy):");
                ui.add(egui::TextEdit::multiline(&mut self.hash_display).desired_width(500.0).desired_rows(5));
            });
        self.show_hash = open;
    }

    fn start_hash(&mut self, path: PathBuf) {
        self.spawn_job("Hashing", move |tx, _cancel| {
            match hash_file(&path) {
                Ok(hashes) => {
                    let _ = tx.send(JobEvent::HashDone { path, hashes });
                }
                Err(e) => {
                    let _ = tx.send(JobEvent::Failed { message: e });
                }
            }
        });
    }

    fn show_settings_dialog(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            return;
        }
        let mut open = self.show_settings;
        let effective_temp = if self.settings.temp_dir.trim().is_empty() {
            temp_root()
        } else {
            PathBuf::from(self.settings.temp_dir.trim())
        };
        let mut changed = false;
        let mut install_explorer: Option<String> = None;
        let mut remove_explorer = false;
        let mut open_engine_prompt = false;
        let mut set_default_clicked = false;
        egui::Window::new("Settings")
            .open(&mut open)
            .resizable(false)
            .default_width(500.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Theme:");
                    egui::ComboBox::from_id_salt("theme_combo")
                        .selected_text(self.settings.theme.clone())
                        .show_ui(ui, |ui| {
                            for t in ["Midnight", "WinRAR", "Dark", "Light"] {
                                if ui.selectable_value(&mut self.settings.theme, t.to_string(), t).changed() {
                                    changed = true;
                                }
                            }
                        });
                    ui.label(RichText::new("(Midnight = true black, WinRAR = classic silver)").small().color(ui.visuals().weak_text_color()));
                });
                if ui.checkbox(&mut self.extract_smart, "Smart extraction by default").changed() {
                    changed = true;
                }
                if ui.checkbox(&mut self.extract_open_after, "Open destination folder after extraction").changed() {
                    changed = true;
                }
                ui.label("Overwrite policy:");
                if ui.radio_value(&mut self.overwrite_choice, OverwriteChoice::Ask, "Ask me").changed() { changed = true; }
                if ui.radio_value(&mut self.overwrite_choice, OverwriteChoice::Overwrite, "Overwrite").changed() { changed = true; }
                if ui.radio_value(&mut self.overwrite_choice, OverwriteChoice::Skip, "Skip existing").changed() { changed = true; }
                ui.horizontal(|ui| {
                    ui.label("Temporary files folder:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.settings.temp_dir)
                            .desired_width(225.0)
                            .hint_text("(system temp)"),
                    );
                    if ui.button("Browse...").clicked() {
                        if let Some(d) = rfd::FileDialog::new().set_title("Temporary files folder").pick_folder() {
                            self.settings.temp_dir = d.to_string_lossy().to_string();
                        }
                    }
                    if ui.small_button("Reset").clicked() {
                        self.settings.temp_dir.clear();
                    }
                });
                ui.label(
                    RichText::new(format!(
                        "Effective: {} - preview and temp extraction files go here; the preview cache is deleted when the archive closes.",
                        effective_temp.display()
                    ))
                    .small()
                    .color(ui.visuals().weak_text_color()),
                );
                if ui.checkbox(&mut self.settings.auto_expand_folders, "Expand folders automatically when opening an archive").changed() { changed = true; }
                if ui.checkbox(&mut self.settings.preview_image, "Hover preview: images (incl. animated GIF)").changed() { changed = true; }
                if ui.checkbox(&mut self.settings.preview_video, "Hover preview: videos (thumbnail + play)").changed() { changed = true; }
                if ui.checkbox(&mut self.settings.preview_audio, "Hover preview: audio (play in-app)").changed() { changed = true; }
                ui.separator();
                ui.label(RichText::new("Explorer integration").strong());
                match &self.engine {
                    Some(e) => {
                        ui.label(format!("7-Zip engine found: {}", e.display()));
                    }
                    None => {
                        ui.label("7-Zip engine not found — RAR/ISO/multi-volume extraction needs it (install 7-Zip, or drop 7z.exe next to BetterWinRAR.exe).");
                        if ui.button("Install 7-Zip engine...").clicked() {
                            open_engine_prompt = true;
                        }
                    }
                }
                // Installed-state line (registry refreshed at most once
                // a second while this dialog is open).
                if self
                    .explorer_checked_at
                    .map(|t| t.elapsed() >= Duration::from_millis(1000))
                    .unwrap_or(true)
                {
                    self.explorer_installed_exe = crate::explorer::installed_exe();
                    self.explorer_checked_at = Some(Instant::now());
                }
                match &self.explorer_installed_exe {
                    Some(p) => {
                        ui.label(format!("Explorer menu installed - right-click verbs run: {p}"));
                    }
                    None => {
                        ui.label("Explorer menu not installed.");
                    }
                }
                ui.horizontal(|ui| {
                    if ui.button("Install / update Explorer right-click menu").clicked() {
                        install_explorer = Some("run".into());
                    }
                    if ui.button("Remove Explorer menu").clicked() {
                        remove_explorer = true;
                    }
                });
                if ui.button("Set BetterWinRAR as the Windows default for archives...").clicked() {
                    set_default_clicked = true;
                }
                ui.label(RichText::new("Adds WinRAR-style right-click verbs (Open with / Extract here / Extract to a folder; Add to archive / Compress to ZIP on any file) and ZIP/7z/RAR associations for your account only, no admin needed. If you move BetterWinRAR.exe to a different folder later, click Install again so the verbs follow it.").small().color(Color32::from_rgb(140, 150, 165)));
                ui.separator();
                ui.label(format!("Settings file (portable): {}", settings_path().display()));
                ui.label("Passwords are never saved to this file — session only.");
            });
        self.show_settings = open;
        if self.settings.temp_dir.trim() != self.temp_dir_applied {
            let want = self.settings.temp_dir.clone();
            self.apply_temp_dir(want);
        }
        if changed {
            self.theme_dirty = true;
            self.sync_settings_from_ui();
            if !self.preview_allowed(self.preview_kind) {
                self.stop_audio();
                self.clear_preview_display();
            }
        }
        if let Some(_) = install_explorer {
            self.install_explorer_menu();
        }
        if remove_explorer {
            self.remove_explorer_menu();
        }
        if open_engine_prompt {
            self.engine_prompt_error = None;
            self.show_engine_prompt = true;
        }
        if set_default_clicked {
            self.set_windows_default();
        }
    }

    fn set_windows_default(&mut self) {
        // Install ProgID associations + capabilities, then open Windows'
        // Default apps page: since Windows 8 the final UserChoice is
        // hash-protected, so Windows requires the user to confirm the pick
        // there (we pre-select nothing, but BetterWinRAR will be listed).
        self.install_explorer_menu();
        match opener::open("ms-settings:defaultapps") {
            Ok(()) => {
                self.status = "Associations installed. In Windows Settings, search \
                    \"BetterWinRAR\" under Default apps and assign it to ZIP / RAR / 7z / TAR."
                    .into();
            }
            Err(e) => {
                self.status = format!(
                    "Associations installed, but Windows Settings could not be opened ({e}). \
                     Open Settings > Apps > Default apps and pick BetterWinRAR."
                );
            }
        }
    }

    fn install_explorer_menu(&mut self) {
        // Native registry install (src/explorer.rs): works from a lone
        // downloaded exe - no PowerShell, no script file needed.
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("betterwinrar.exe"));
        match crate::explorer::install(&exe) {
            Ok(m) => {
                self.status = format!(
                    "{m} To make BetterWinRAR the default app for archives too, use 'Set BetterWinRAR as the Windows default...' here in Settings."
                );
            }
            Err(e) => {
                self.status = format!("Explorer menu install failed: {e}");
            }
        }
        self.explorer_checked_at = None;
    }

    fn remove_explorer_menu(&mut self) {
        match crate::explorer::remove() {
            Ok(m) => {
                self.status = m;
            }
            Err(e) => {
                self.status = format!("Explorer menu removal failed: {e}");
            }
        }
        self.explorer_checked_at = None;
    }

    fn show_info_dialog(&mut self, ctx: &egui::Context) {
        if !self.show_info {
            return;
        }
        let mut open = self.show_info;
        let mut cancelled = false;
        let mut toggled_fav = false;
        let info: Vec<(String, String)> = match &self.archive_path {
            Some(p) => {
                let kind = detect_kind(p);
                let meta_len = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
                let total_in: u64 = self.entries.iter().map(|e| e.file_count_size()).sum();
                let mut total_packed: u64 = self.entries.iter().map(|e| e.packed).sum();
                if total_packed == 0 {
                    total_packed = meta_len;
                }
                vec![
                    ("File name".into(), p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()),
                    ("Path".into(), p.display().to_string()),
                    ("Archive type".into(), kind.label().to_string()),
                    ("Archive size".into(), format!("{} bytes ({})", meta_len, format_bytes(meta_len))),
                    ("Entries".into(), self.entries.len().to_string()),
                    ("Uncompressed size".into(), format_bytes(total_in)),
                    ("Packed size".into(), format_bytes(total_packed)),
                    (
                        "Compression ratio".into(),
                        if total_in > 0 {
                            format!("{:.1}%", total_packed as f64 * 100.0 / total_in as f64)
                        } else {
                            "-".into()
                        },
                    ),
                    (
                        "Encrypted entries".into(),
                        if self.any_encrypted() { "yes" } else { "no" }.to_string(),
                    ),
                    (
                        "7-Zip engine".into(),
                        self.engine
                            .as_ref()
                            .map(|e| e.display().to_string())
                            .unwrap_or_else(|| "not found (needed for RAR/ISO)".into()),
                    ),
                ]
            }
            None => Vec::new(),
        };
        let volumes: Vec<String> = self
            .volume
            .as_ref()
            .map(|v| v.parts.iter().map(|p| p.display().to_string()).collect())
            .unwrap_or_default();
        let missing_volume = self.volume.as_ref().and_then(|v| v.missing.clone());
        let comment = self.comment.clone();
        let is_fav = self
            .archive_path
            .as_ref()
            .map(|p| self.settings.favorites.iter().any(|f| Path::new(f) == p))
            .unwrap_or(false);
        egui::Window::new("Archive information")
            .open(&mut open)
            .resizable(false)
            .default_width(560.0)
            .show(ctx, |ui| {
                for (k, v) in &info {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("{k}:")).strong());
                        ui.label(v);
                    });
                }
                if !volumes.is_empty() {
                    ui.separator();
                    ui.label(RichText::new("Volumes in this set:").strong());
                    for v in &volumes {
                        ui.label(v);
                    }
                    if let Some(m) = &missing_volume {
                        ui.label(RichText::new(format!("Missing volume: {m}")).color(Color32::from_rgb(220, 60, 60)));
                    }
                }
                if let Some(c) = &comment {
                    ui.separator();
                    ui.label(RichText::new("Archive comment:").strong());
                    ui.label(c);
                }
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button(if is_fav { "Remove from Favorites" } else { "Add to Favorites" }).clicked() {
                        toggled_fav = true;
                    }
                    if ui.button("Close").clicked() {
                        cancelled = true;
                    }
                });
            });
        self.show_info = open && !cancelled;
        if toggled_fav {
            self.toggle_favorite_current();
        }
    }

    fn show_delete_dialog(&mut self, ctx: &egui::Context) {
        if !self.show_delete {
            return;
        }
        let mut open = self.show_delete;
        let mut confirmed = false;
        let mut cancelled = false;
        let preview = self.delete_preview.clone();
        egui::Window::new("Delete entries")
            .open(&mut open)
            .resizable(false)
            .default_width(480.0)
            .show(ctx, |ui| {
                ui.label(format!(
                    "Delete {} selected entr{} from the archive? The archive will be rewritten without {}.\nThis cannot be undone.",
                    preview.len(),
                    if preview.len() == 1 { "y" } else { "ies" },
                    if preview.len() == 1 { "it" } else { "them" }
                ));
                egui::ScrollArea::vertical().max_height(130.0).show(ui, |ui| {
                    for name in preview.iter().take(50) {
                        ui.label(name);
                    }
                    if preview.len() > 50 {
                        ui.label(format!("... and {} more", preview.len() - 50));
                    }
                });
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Delete").clicked() {
                        confirmed = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancelled = true;
                    }
                });
            });
        self.show_delete = open && !cancelled;
        if confirmed {
            self.show_delete = false;
            self.start_delete_job();
        }
    }

    fn start_delete_job(&mut self) {
        let Some(archive) = self.archive_path.clone() else { return };
        let remove: HashSet<String> = self.delete_preview.iter().cloned().collect();
        let count = remove.len();
        let password = self.current_password.clone();
        self.spawn_job("Deleting entries", move |tx, cancel| {
            let txp = tx.clone();
            let mut prog = move |ev: ProgressEvent| {
                let _ = txp.send(JobEvent::Progress(ev));
            };
            match delete_entries(&archive, &remove, password, &cancel, &mut prog) {
                Ok(rep) => {
                    let _ = tx.send(JobEvent::Done {
                        summary: format!(
                            "Deleted {count} entr{} from {} ({} entries remain, {}).",
                            if count == 1 { "y" } else { "ies" },
                            archive.display(),
                            rep.entries,
                            format_bytes(rep.bytes_out)
                        ),
                        open_archive: None,
                        open_password: None,
                        refresh_current: true,
                    });
                }
                Err(e) => {
                    let _ = tx.send(JobEvent::Failed { message: e });
                }
            }
        });
    }

    fn show_comment_dialog(&mut self, ctx: &egui::Context) {
        if !self.show_comment {
            return;
        }
        let mut open = self.show_comment;
        let mut confirmed = false;
        let mut cancelled = false;
        egui::Window::new("ZIP archive comment")
            .open(&mut open)
            .resizable(false)
            .default_width(520.0)
            .show(ctx, |ui| {
                ui.label("Comment stored inside the ZIP archive (WinRAR-compatible):");
                ui.add(
                    egui::TextEdit::multiline(&mut self.comment_text)
                        .desired_width(480.0)
                        .desired_rows(6)
                        .hint_text("Type a comment... (empty clears it)"),
                );
                ui.label(RichText::new(format!("{} characters", self.comment_text.len())).small());
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Save comment").clicked() {
                        confirmed = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancelled = true;
                    }
                });
            });
        self.show_comment = open && !cancelled;
        if confirmed {
            self.show_comment = false;
            self.start_set_comment_job();
        }
    }

    fn start_set_comment_job(&mut self) {
        let Some(archive) = self.archive_path.clone() else { return };
        let comment = self.comment_text.clone();
        self.spawn_job("Saving comment", move |tx, _cancel| {
            match set_zip_comment(&archive, &comment) {
                Ok(()) => {
                    let _ = tx.send(JobEvent::Done {
                        summary: format!("Comment saved in {}.", archive.display()),
                        open_archive: None,
                        open_password: None,
                        refresh_current: true,
                    });
                }
                Err(e) => {
                    let _ = tx.send(JobEvent::Failed { message: e });
                }
            }
        });
    }

    /// Video preview top-right buttons (mute / fullscreen / close).
    /// Padlock toggle for the video preview: while locked, the preview
    /// stays pinned (keeps playing) even if the pointer moves to blank
    /// areas or another tab, until unlocked or closed with X.
    fn video_lock_button(&mut self, ui: &mut egui::Ui) {
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(38.0, 34.0), egui::Sense::click());
        {
            let painter = ui.painter();
            if resp.hovered() {
                painter.rect_filled(
                    rect,
                    egui::Rounding::same(4.0),
                    dim_color(ui.visuals().selection.bg_fill, 140),
                );
            }
            let locked = self.video_pinned;
            let body_c = if locked {
                Color32::from_rgb(255, 200, 60)
            } else {
                Color32::from_rgb(175, 175, 185)
            };
            let body = egui::Rect::from_min_size(
                egui::pos2(rect.left() + 11.0, rect.top() + 15.0),
                egui::vec2(16.0, 13.0),
            );
            // shackle: raised with a gap when unlocked, closed when locked
            let lift = if locked { 0.0f32 } else { -3.5f32 };
            let mut pts: Vec<egui::Pos2> = Vec::new();
            for i in 0..=8 {
                let a = std::f64::consts::PI * i as f64 / 8.0;
                pts.push(egui::pos2(
                    body.left() + 8.0 + (a.cos() * 5.0) as f32,
                    body.top() + lift - (a.sin() * 6.0) as f32,
                ));
            }
            painter.add(egui::Shape::line(pts, egui::Stroke::new(2.0_f32, body_c)));
            if locked {
                painter.rect_filled(body, egui::Rounding::same(2.0), body_c);
            } else {
                painter.rect_stroke(body, egui::Rounding::same(2.0), egui::Stroke::new(1.5_f32, body_c));
            }
            painter.circle_filled(
                body.center(),
                2.2,
                if locked { Color32::from_rgb(40, 30, 0) } else { body_c },
            );
        }
        if resp.clicked() {
            self.video_pinned = !self.video_pinned;
            ole_log(&format!("video lock toggled -> pinned={}", self.video_pinned));
        }
        resp.on_hover_text(if self.video_pinned {
            "Unlock preview (pinned: keeps playing when pointer moves away)"
        } else {
            "Pin preview (keep playing when pointer moves away)"
        });
    }

    fn video_top_buttons(&mut self, ui: &mut egui::Ui, fullscreen: bool, include_lock: bool) {
                                    ui.horizontal(|ui| {
                                        if include_lock {
                                            self.video_lock_button(ui);
                                        }
                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                            // close button (far top-right, Windows-style): instant close
                                            let (crect, cresp) = ui.allocate_exact_size(
                                                egui::vec2(38.0, 34.0),
                                                egui::Sense::click(),
                                            );
                                            {
                                                let painter = ui.painter();
                                                if cresp.hovered() {
                                                    painter.rect_filled(
                                                        crect,
                                                        egui::Rounding::same(4.0),
                                                        Color32::from_rgba_premultiplied(200, 60, 60, 170),
                                                    );
                                                }
                                                let cross = egui::Stroke::new(
                                                    2.0_f32,
                                                    if cresp.hovered() { Color32::WHITE } else { Color32::from_rgb(230, 230, 235) },
                                                );
                                                painter.line_segment(
                                                    [egui::pos2(crect.left() + 12.0, crect.top() + 10.0), egui::pos2(crect.right() - 12.0, crect.bottom() - 10.0)],
                                                    cross,
                                                );
                                                painter.line_segment(
                                                    [egui::pos2(crect.left() + 12.0, crect.bottom() - 10.0), egui::pos2(crect.right() - 12.0, crect.top() + 10.0)],
                                                    cross,
                                                );
                                            }
                                            if cresp.clicked() {
                                                self.close_preview();
                                            }
                                            let _ = cresp.clone().on_hover_text("Close preview");
                                            // fullscreen toggle (between mute and close)
                                            let (frect, fresp) = ui.allocate_exact_size(
                                                egui::vec2(38.0, 34.0),
                                                egui::Sense::click(),
                                            );
                                            {
                                                let painter = ui.painter();
                                                if fresp.hovered() {
                                                    painter.rect_filled(
                                                        frect,
                                                        egui::Rounding::same(4.0),
                                                        dim_color(ui.visuals().selection.bg_fill, 140),
                                                    );
                                                }
                                                let sw = egui::Stroke::new(1.8_f32, Color32::WHITE);
                                                let (x0, y0) = (frect.left() + 9.0, frect.top() + 8.0);
                                                let (x1, y1) = (frect.right() - 9.0, frect.bottom() - 8.0);
                                                let l = 7.0f32;
                                                if fullscreen {
                                                    // inward arrows (exit fullscreen)
                                                    for (cx, cy, sx, sy) in [
                                                        (x0 + 3.0, y0 + 3.0, 1.0f32, 1.0f32),
                                                        (x1 - 3.0, y0 + 3.0, -1.0, 1.0),
                                                        (x0 + 3.0, y1 - 3.0, 1.0, -1.0),
                                                        (x1 - 3.0, y1 - 3.0, -1.0, -1.0),
                                                    ] {
                                                        painter.line_segment(
                                                            [egui::pos2(cx - sx * 8.0, cy), egui::pos2(cx, cy)],
                                                            sw,
                                                        );
                                                        painter.line_segment(
                                                            [egui::pos2(cx, cy - sy * 8.0), egui::pos2(cx, cy)],
                                                            sw,
                                                        );
                                                        painter.line_segment(
                                                            [egui::pos2(cx, cy), egui::pos2(cx - sx * 5.0, cy + sy * 5.0)],
                                                            sw,
                                                        );
                                                    }
                                                } else {
                                                    // corner brackets (enter fullscreen)
                                                    for seg in [
                                                        [egui::pos2(x0, y0 + l), egui::pos2(x0, y0)],
                                                        [egui::pos2(x0, y0), egui::pos2(x0 + l, y0)],
                                                        [egui::pos2(x1 - l, y0), egui::pos2(x1, y0)],
                                                        [egui::pos2(x1, y0), egui::pos2(x1, y0 + l)],
                                                        [egui::pos2(x0, y1 - l), egui::pos2(x0, y1)],
                                                        [egui::pos2(x0, y1), egui::pos2(x0 + l, y1)],
                                                        [egui::pos2(x1 - l, y1), egui::pos2(x1, y1)],
                                                        [egui::pos2(x1, y1), egui::pos2(x1, y1 - l)],
                                                    ] {
                                                        painter.line_segment(seg, sw);
                                                    }
                                                }
                                            }
                                            if fresp.clicked() {
                                                self.video_fullscreen = !self.video_fullscreen;
                                                ole_log(&format!("fullscreen button clicked -> {}", self.video_fullscreen));
                                                if !self.video_fullscreen {
                                                    self.preview_reanchor = true; self.preview_keep_until = Some(Instant::now() + Duration::from_secs(5));
                                                    self.preview_last_seen = Instant::now();
                                                }
                                            }
                                            let _ = fresp.clone().on_hover_text(if fullscreen { "Exit fullscreen (Esc)" } else { "Fullscreen" });
                                            let (mrect, mresp) = ui.allocate_exact_size(
                                                egui::vec2(38.0, 34.0),
                                                egui::Sense::click(),
                                            );
                                            {
                                                let painter = ui.painter();
                                                if mresp.hovered() {
                                                    painter.rect_filled(
                                                        mrect,
                                                        egui::Rounding::same(4.0),
                                                        dim_color(ui.visuals().selection.bg_fill, 140),
                                                    );
                                                }
                                                let c = mrect.center();
                                                let icon_c = if self.video_muted {
                                                    Color32::from_rgb(240, 100, 100)
                                                } else {
                                                    Color32::WHITE
                                                };
                                                painter.add(egui::Shape::convex_polygon(
                                                    vec![
                                                        egui::pos2(mrect.left() + 7.0, c.y - 3.0),
                                                        egui::pos2(mrect.left() + 12.0, c.y - 3.0),
                                                        egui::pos2(mrect.left() + 19.0, c.y - 9.0),
                                                        egui::pos2(mrect.left() + 19.0, c.y + 9.0),
                                                        egui::pos2(mrect.left() + 12.0, c.y + 3.0),
                                                        egui::pos2(mrect.left() + 7.0, c.y + 3.0),
                                                    ],
                                                    icon_c,
                                                    egui::Stroke::NONE,
                                                ));
                                                if self.video_muted {
                                                    let xs = egui::Stroke::new(2.0_f32, Color32::from_rgb(240, 100, 100));
                                                    painter.line_segment(
                                                        [egui::pos2(mrect.right() - 13.0, c.y - 7.0), egui::pos2(mrect.right() - 5.0, c.y + 7.0)],
                                                        xs,
                                                    );
                                                    painter.line_segment(
                                                        [egui::pos2(mrect.right() - 13.0, c.y + 7.0), egui::pos2(mrect.right() - 5.0, c.y - 7.0)],
                                                        xs,
                                                    );
                                                } else {
                                                    let wave = egui::Stroke::new(2.0_f32, Color32::WHITE);
                                                    for r in [7.0f32, 12.0] {
                                                        let mut pts: Vec<egui::Pos2> = Vec::new();
                                                        let mut a = -0.7f32;
                                                        while a <= 0.7 {
                                                            pts.push(egui::pos2(
                                                                mrect.left() + 20.0 + r * a.cos(),
                                                                c.y + r * a.sin(),
                                                            ));
                                                            a += 0.175;
                                                        }
                                                        painter.add(egui::Shape::line(pts, wave));
                                                    }
                                                }
                                            }
                                            if mresp.clicked() {
                                                self.video_muted = !self.video_muted;
                                                if let Some(tx) = &self.audio_cmd_tx {
                                                    let _ = tx.send(AudioCmd::SetVolume(if self.video_muted { 0.0 } else { 1.0 }));
                                                }
                                            }
                                            let _ = mresp.clone().on_hover_text(if self.video_muted { "Unmute" } else { "Mute" });
                                        });
                                    });
    }

    /// Video preview seek bar, title/time row and action buttons.
    fn video_controls(
        &mut self,
        ui: &mut egui::Ui,
        duration: Option<f64>,
        pointer: egui::Pos2,
        video_frames: u32,
        disp_w: f32,
        streaming: bool,
        video_paused: bool,
        file_path: &Option<PathBuf>,
        title: &str,
    ) {
                                    // seek bar
                                    let elapsed = video_frames as f64 / 30.0;
                                    let frac = match duration {
                                        Some(d) if d > 0.0 => (elapsed / d).clamp(0.0, 1.0) as f32,
                                        _ => 0.0,
                                    };
                                    let (srect, sresp) = ui.allocate_exact_size(
                                        egui::vec2(disp_w, 18.0),
                                        egui::Sense::click_and_drag(),
                                    );
                                    let mut frac_disp = frac;
                                    if sresp.dragged() {
                                        frac_disp = ((pointer.x - srect.left()) / srect.width()).clamp(0.0, 1.0);
                                    }
                                    {
                                        let painter = ui.painter();
                                        let cy = srect.center().y;
                                        let track = egui::Rect::from_min_size(
                                            egui::pos2(srect.left(), cy - 3.0),
                                            egui::vec2(srect.width(), 6.0),
                                        );
                                        painter.rect_filled(
                                            track,
                                            egui::Rounding::same(3.0),
                                            dim_color(ui.visuals().text_color(), 70),
                                        );
                                        let filled_w = track.width() * frac_disp;
                                        if filled_w > 4.0 {
                                            painter.rect_filled(
                                                egui::Rect::from_min_size(track.min, egui::vec2(filled_w, 6.0)),
                                                egui::Rounding::same(3.0),
                                                ui.visuals().selection.bg_fill,
                                            );
                                        }
                                        let kx = srect.left() + srect.width() * frac_disp;
                                        painter.circle_filled(egui::pos2(kx, cy), 7.0, Color32::WHITE);
                                        painter.circle_stroke(
                                            egui::pos2(kx, cy),
                                            7.0,
                                            egui::Stroke::new(1.5_f32, ui.visuals().selection.bg_fill),
                                        );
                                    }
                                    if let Some(d) = duration {
                                        if d > 0.0 {
                                            let seek_target = if sresp.drag_stopped() || sresp.clicked() {
                                                Some(((pointer.x - srect.left()) / srect.width()).clamp(0.0, 1.0) as f64 * d)
                                            } else {
                                                None
                                            };
                                            if let Some(t) = seek_target {
                                                self.seek_video_to(t);
                                            }
                                        }
                                    }
                                    // title + time row
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new(title).strong().size(15.0));
                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                            let tlabel = match duration {
                                                Some(d) => format!("{} / {}", fmt_duration_clock(elapsed), fmt_duration_clock(d)),
                                                None => String::new(),
                                            };
                                            ui.label(RichText::new(tlabel).small().color(ui.visuals().weak_text_color()));
                                        });
                                    });
                                    if streaming {
                                        if preview_button(ui, if video_paused { "Resume preview" } else { "Pause preview" }, true) {
                                            self.toggle_video_stream();
                                        }
                                        if preview_button(ui, "Stop preview", false) {
                                            self.stop_video_stream();
                                        }
                                        if preview_button(ui, "Open in player (with sound)", false) {
                                            if let Some(p) = &file_path {
                                                if let Err(e) = opener::open(p) {
                                                    self.status = format!("Cannot play video: {e}");
                                                }
                                            }
                                        }
                                    } else {
                                        ui.label(RichText::new("30 fps preview with sound - Open in player for full quality").small().color(ui.visuals().weak_text_color()));
                                        if preview_button(ui, "Open in player", false) {
                                            if let Some(p) = &file_path {
                                                if let Err(e) = opener::open(p) {
                                                    self.status = format!("Cannot play video: {e}");
                                                }
                                            }
                                        }
                                    }
    }

    fn show_preview_overlay(&mut self, ctx: &egui::Context) {
        if !self.preview_allowed(self.preview_kind) {
            return;
        }
        if self.preview_entry.is_none()
            || matches!(self.preview_state, PreviewState::Idle)
        {
            return;
        }
        let screen = ctx.screen_rect();
        // No hover position (e.g. cursor over the native title bar right
        // after leaving fullscreen): keep drawing at the frozen position
        // instead of skipping the overlay entirely.
        let pointer = ctx
            .input(|i| i.pointer.hover_pos())
            .or(self.preview_pos)
            .unwrap_or_else(|| screen.center());
        let tex = if self.preview_state == PreviewState::Ready {
            self.preview_frames.get(self.preview_frame_idx).cloned()
        } else {
            None
        };
        let (title, info, state) = (
            self.preview_title.clone(),
            self.preview_info.clone(),
            self.preview_state,
        );
        let kind = self.preview_kind;
        let file_path = self.preview_file_path.clone();
        let duration = self.preview_duration;
        let playing = self.audio_playing;
        let audio_pos = self.audio_pos_cached;
        let streaming = self.video_frame_rx.is_some();
        let video_paused = self.video_paused;
        let video_frames = self.video_frames_shown;
        let video_tex = if streaming { self.video_texture.clone() } else { None };
        let dims = self
            .preview_dims
            .get(self.preview_frame_idx)
            .copied()
            .unwrap_or([0, 0]);
        let vdims = if streaming { self.video_dims } else { dims };
        let shown_w = if dims[0] > 0 { 540.0 } else { 320.0 };
        let fullscreen = self.video_fullscreen && kind == PreviewKind::Video;
        // Fullscreen playback size: picture fills the screen edge-to-edge
        // (aspect preserved, centred); buttons/controls overlay on it.
        let fs_size: Option<(f32, f32)> = if fullscreen {
            let (iw, ih) = (vdims[0].max(1) as f32, vdims[1].max(1) as f32);
            let max_w = screen.width().max(320.0);
            let max_h = screen.height().max(240.0);
            let s = (max_w / iw).min(max_h / ih);
            Some((iw * s, ih * s))
        } else {
            None
        };
        // freeze the position once shown: the box must not run away from
        // the cursor while the user moves into it to click its buttons
        let mut pos = if fullscreen {
            match fs_size {
                Some((dw, dh)) => egui::pos2(
                    (screen.center().x - dw / 2.0).max(screen.left()),
                    (screen.center().y - dh / 2.0).max(screen.top()),
                ),
                None => screen.min,
            }
        } else if self.preview_reanchor {
            // Leaving fullscreen: put the card so the cursor is inside it
            // (down-right of the cursor would be outside and hover-dismiss
            // would kill the preview ~700ms later).
            egui::pos2(pointer.x - 160.0, pointer.y - 120.0)
        } else {
            self.preview_pos
                .unwrap_or_else(|| egui::pos2(pointer.x + 18.0, pointer.y + 18.0))
        };
        if !fullscreen {
            pos.x = pos.x.min((screen.right() - shown_w - 24.0).max(screen.left() + 4.0)).max(screen.left() + 4.0);
            pos.y = pos.y.min((screen.bottom() - 620.0).max(screen.top() + 4.0)).max(screen.top());
            if self.preview_reanchor {
                ole_log(&format!("preview reanchor consumed -> pos {pos:?} pointer {pointer:?}"));
                self.preview_reanchor = false;
            }
            self.preview_pos = Some(pos);
        }
        let mut captured_rect: Option<egui::Rect> = None;
        egui::Area::new(egui::Id::new("hover_preview"))
            .fixed_pos(pos)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                if fullscreen {
                    // black backdrop filling the (OS-fullscreen) viewport
                    ui.painter().rect_filled(screen, egui::Rounding::same(0.0), Color32::BLACK);
                }
                let frame = if fullscreen {
                    egui::Frame::none()
                } else {
                    egui::Frame::window(&ctx.style())
                };
                let resp = frame.show(ui, |ui| {
                    ui.set_max_width(match fs_size {
                        Some((w, _)) => w,
                        None => 560.0,
                    });
                    match state {
                        PreviewState::Loading => {
                            ui.label(RichText::new(&title).strong().size(15.0));
                            ui.label("Loading preview (extracting temp copy)...");
                        }
                        PreviewState::Failed => {
                            ui.label(RichText::new(&title).strong().size(15.0));
                            ui.label(format!("No preview available ({info})"));
                        }
                        PreviewState::Ready => {
                            match kind {
                                PreviewKind::Image => {
                                    if let Some(tex) = tex {
                                        let (w, h) = (dims[0].max(1) as f32, dims[1].max(1) as f32);
                                        let scale = (540.0 / w).min(540.0 / h).min(3.0);
                                        let size = egui::vec2(w * scale, h * scale);
                                        let sized = egui::load::SizedTexture {
                                            id: tex.id(),
                                            size: egui::vec2(dims[0] as f32, dims[1] as f32),
                                        };
                                        ui.add(
                                            egui::Image::new(sized)
                                                .fit_to_exact_size(size)
                                                .maintain_aspect_ratio(true),
                                        );
                                    }
                                    ui.label(RichText::new(&title).strong().size(15.0));
                                    ui.label(RichText::new(&info).small().color(ui.visuals().weak_text_color()));
                                }
                                PreviewKind::Audio => {
                                    // music-note graphic
                                    let (note_rect, _) = ui.allocate_exact_size(
                                        egui::vec2(460.0, 56.0),
                                        egui::Sense::hover(),
                                    );
                                    {
                                        let painter = ui.painter();
                                        let nc = Color32::from_rgb(100, 165, 255);
                                        let c = note_rect.center();
                                        let head = |painter: &egui::Painter, cx: f32, cy: f32| {
                                            painter.add(egui::Shape::ellipse_filled(
                                                egui::pos2(cx, cy),
                                                egui::vec2(11.0, 8.0),
                                                nc,
                                            ));
                                        };
                                        head(painter, c.x - 42.0, c.y + 16.0);
                                        head(painter, c.x + 34.0, c.y + 10.0);
                                        let stem = egui::Stroke::new(3.0_f32, nc);
                                        painter.line_segment(
                                            [egui::pos2(c.x - 32.0, c.y + 14.0), egui::pos2(c.x - 32.0, c.y - 20.0)],
                                            stem,
                                        );
                                        painter.line_segment(
                                            [egui::pos2(c.x + 44.0, c.y + 8.0), egui::pos2(c.x + 44.0, c.y - 26.0)],
                                            stem,
                                        );
                                        painter.line_segment(
                                            [egui::pos2(c.x - 32.0, c.y - 20.0), egui::pos2(c.x + 44.0, c.y - 26.0)],
                                            egui::Stroke::new(7.0_f32, nc),
                                        );
                                    }
                                    ui.label(RichText::new(&title).strong().size(15.0));
                                    ui.label(RichText::new(&info).small().color(ui.visuals().weak_text_color()));
                                    if let Some(dur) = duration {
                                        let frac = audio_pos
                                            .map(|p| (p / dur).clamp(0.0, 1.0) as f32)
                                            .unwrap_or(0.0);
                                        ui.add(
                                            egui::ProgressBar::new(frac)
                                                .desired_width(460.0)
                                                .text(format!(
                                                    "{}/{}",
                                                    fmt_duration_clock(audio_pos.unwrap_or(0.0)),
                                                    fmt_duration_clock(dur)
                                                )),
                                        );
                                    }
                                    if preview_button(ui, if playing { "Pause" } else { "Play" }, true) {
                                        self.toggle_audio();
                                    }
                                    if preview_button(ui, "Stop", false) {
                                        self.stop_audio();
                                    }
                                }
                                PreviewKind::Video => {
                                    if !fullscreen {
                                        self.video_top_buttons(ui, fullscreen, true);
                                    }
                                    // frame area with center play/pause overlay button
                                    let (iw, ih) = (vdims[0].max(1) as f32, vdims[1].max(1) as f32);
                                    let (disp_w, disp_h) = if let Some((fw, fh)) = fs_size {
                                        (fw, fh)
                                    } else {
                                        let avail_w = ui.available_width();
                                        let scale = (avail_w / iw).min(540.0 / iw).min(540.0 / ih).min(3.0);
                                        (iw * scale, ih * scale)
                                    };
                                    let (img_rect, img_resp) = ui.allocate_exact_size(
                                        egui::vec2(disp_w, disp_h),
                                        egui::Sense::click(),
                                    );
                                    {
                                        let painter = ui.painter();
                                        let show_tex = if streaming {
                                            video_tex.clone().or_else(|| tex.clone())
                                        } else {
                                            tex.clone()
                                        };
                                        if let Some(stex) = show_tex {
                                            painter.image(
                                                stex.id(),
                                                img_rect,
                                                egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1.0, 1.0)),
                                                Color32::WHITE,
                                            );
                                        } else {
                                            painter.rect_filled(
                                                img_rect,
                                                egui::Rounding::same(4.0),
                                                Color32::from_rgb(38, 38, 46),
                                            );
                                            let hole = Color32::from_rgb(200, 200, 210);
                                            for i in 0..9 {
                                                let y = img_rect.top() + 14.0 + (i as f32) * ((img_rect.height() - 28.0) / 8.0);
                                                painter.rect_filled(
                                                    egui::Rect::from_min_size(egui::pos2(img_rect.left() + 8.0, y), egui::vec2(6.0, 9.0)),
                                                    egui::Rounding::same(1.0),
                                                    hole,
                                                );
                                                painter.rect_filled(
                                                    egui::Rect::from_min_size(egui::pos2(img_rect.right() - 14.0, y), egui::vec2(6.0, 9.0)),
                                                    egui::Rounding::same(1.0),
                                                    hole,
                                                );
                                            }
                                        }
                                    }
                                    // center button only when paused/not started;
                                    // while playing it hides (click frame to pause)
                                    let show_center_btn = !streaming || video_paused;
                                    let mut center_clicked = false;
                                    if show_center_btn {
                                    let btn_rect = egui::Rect::from_center_size(
                                        img_rect.center(),
                                        egui::vec2(68.0, 68.0),
                                    );
                                    let btn_resp = ui.interact(
                                        btn_rect,
                                        egui::Id::new("video_center_btn"),
                                        egui::Sense::click(),
                                    );
                                    {
                                        let painter = ui.painter();
                                        let bg_a = if btn_resp.hovered() { 205 } else { 160 };
                                        painter.circle_filled(
                                            btn_rect.center(),
                                            32.0,
                                            Color32::from_rgba_premultiplied(0, 0, 0, bg_a),
                                        );
                                        painter.circle_stroke(
                                            btn_rect.center(),
                                            32.0,
                                            egui::Stroke::new(1.5_f32, Color32::from_rgba_premultiplied(255, 255, 255, 190)),
                                        );
                                        let c = btn_rect.center();
                                        if streaming && !video_paused {
                                            painter.rect_filled(
                                                egui::Rect::from_min_size(egui::pos2(c.x - 11.0, c.y - 13.0), egui::vec2(8.0, 26.0)),
                                                egui::Rounding::same(1.5),
                                                Color32::WHITE,
                                            );
                                            painter.rect_filled(
                                                egui::Rect::from_min_size(egui::pos2(c.x + 3.0, c.y - 13.0), egui::vec2(8.0, 26.0)),
                                                egui::Rounding::same(1.5),
                                                Color32::WHITE,
                                            );
                                        } else {
                                            painter.add(egui::Shape::convex_polygon(
                                                vec![
                                                    egui::pos2(c.x - 10.0, c.y - 15.0),
                                                    egui::pos2(c.x - 10.0, c.y + 15.0),
                                                    egui::pos2(c.x + 18.0, c.y),
                                                ],
                                                Color32::WHITE,
                                                egui::Stroke::NONE,
                                            ));
                                        }
                                    }
                                    if btn_resp.clicked() {
                                        center_clicked = true;
                                    }
                                    if btn_resp.hovered() {
                                        ui.ctx().request_repaint();
                                    }
                                    }
                                    // Single click anywhere on the picture toggles
                                    // pause/resume. (No double-click action here:
                                    // a quick pause->resume would otherwise be
                                    // swallowed as a double-click.)
                                    if center_clicked || img_resp.clicked() {
                                        self.toggle_video_stream();
                                    }
                                    if fullscreen {
                                        // Buttons + controls overlaid on the picture
                                        // (true fullscreen: picture is edge-to-edge).
                                        let top_rect = egui::Rect::from_min_size(
                                            egui::pos2(img_rect.right() - 158.0, img_rect.top() + 6.0),
                                            egui::vec2(150.0, 34.0),
                                        );
                                        // dark backdrop so the white icons stay
                                        // readable over bright video frames
                                        let top_back = egui::Rect::from_min_size(
                                            egui::pos2(top_rect.left() - 8.0, top_rect.top()),
                                            egui::vec2(top_rect.width() + 16.0, top_rect.height() + 12.0),
                                        );
                                        ui.painter().rect_filled(
                                            top_back,
                                            egui::Rounding { nw: 0.0, ne: 0.0, sw: 6.0, se: 6.0 },
                                            Color32::from_rgba_premultiplied(0, 0, 0, 180),
                                        );
                                        ui.allocate_new_ui(egui::UiBuilder::new().max_rect(top_rect), |ui| {
                                            self.video_top_buttons(ui, true, false);
                                        });
                                        // lock button overlaid at picture top-left
                                        let lock_rect = egui::Rect::from_min_size(
                                            egui::pos2(img_rect.left() + 6.0, img_rect.top() + 6.0),
                                            egui::vec2(38.0, 34.0),
                                        );
                                        ui.painter().rect_filled(
                                            lock_rect.expand(4.0),
                                            egui::Rounding::same(6.0),
                                            Color32::from_rgba_premultiplied(0, 0, 0, 180),
                                        );
                                        ui.allocate_new_ui(egui::UiBuilder::new().max_rect(lock_rect), |ui| {
                                            self.video_lock_button(ui);
                                        });
                                        let strip_h = 172.0;
                                        let strip = egui::Rect::from_min_size(
                                            egui::pos2(img_rect.left(), img_rect.bottom() - strip_h),
                                            egui::vec2(img_rect.width(), strip_h),
                                        );
                                        ui.painter().rect_filled(
                                            strip,
                                            egui::Rounding::same(0.0),
                                            Color32::from_rgba_premultiplied(0, 0, 0, 175),
                                        );
                                        ui.allocate_new_ui(egui::UiBuilder::new().max_rect(strip), |ui| {
                                            self.video_controls(ui, duration, pointer, video_frames, disp_w, streaming, video_paused, &file_path, &title);
                                        });
                                    } else {
                                        self.video_controls(ui, duration, pointer, video_frames, disp_w, streaming, video_paused, &file_path, &title);
                                    }
                                }
                            }
                        }
                        PreviewState::Idle => {}
                    }
                });
                captured_rect = Some(resp.response.rect);
            });
        self.preview_overlay_rect = captured_rect;
        // keep repainting while an animated GIF preview is on screen
        if self.preview_state == PreviewState::Ready && self.preview_frames.len() > 1 {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }

    fn show_drag_chip(&mut self, ctx: &egui::Context) {
        if !self.drag_out_started {
            return;
        }
        let Some(base) = self.drag_out_last_ptr.or(self.drag_out_press_pos) else { return };
        let screen = ctx.screen_rect();
        let mut pos = egui::pos2(base.x + 16.0, base.y + 16.0);
        pos.x = pos.x.min((screen.right() - 260.0).max(screen.left() + 4.0));
        pos.y = pos.y.min((screen.bottom() - 90.0).max(screen.top() + 4.0));
        let name_label = if self.drag_out_ready && self.drag_out_paths.len() > 1 {
            format!("{} files", self.drag_out_paths.len())
        } else if let Some(p) = self.drag_out_paths.first() {
            p.file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "file".into())
        } else if let Some(ei) = self.drag_out_press_entry {
            self.entries
                .get(ei)
                .map(|e| e.name.rsplit('/').next().unwrap_or(&e.name).to_string())
                .unwrap_or_else(|| "file".into())
        } else {
            "file".into()
        };
        let sub = if self.drag_out_ready {
            "Release outside to copy"
        } else if self.drag_out_rx.is_some() {
            "Extracting temp copy..."
        } else {
            "Drop outside to copy"
        };
        egui::Area::new(egui::Id::new("drag_out_chip"))
            .fixed_pos(pos)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::window(&ctx.style()).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let (fr, _) = ui.allocate_exact_size(egui::vec2(18.0, 20.0), egui::Sense::hover());
                        let painter = ui.painter();
                        let pr = egui::Rect::from_min_size(
                            egui::pos2(fr.left() + 3.0, fr.top() + 3.0),
                            egui::vec2(12.0, 15.0),
                        );
                        painter.rect_filled(pr, egui::Rounding::same(1.0), Color32::from_rgb(235, 235, 238));
                        painter.rect_stroke(
                            pr,
                            egui::Rounding::same(1.0),
                            egui::Stroke::new(1.0_f32, Color32::from_rgba_premultiplied(110, 110, 125, 210)),
                        );
                        ui.vertical(|ui| {
                            ui.label(RichText::new(name_label).strong());
                            ui.label(RichText::new(sub).small().color(ui.visuals().weak_text_color()));
                        });
                    });
                });
            });
    }

    fn show_about_dialog(&mut self, ctx: &egui::Context) {
        if !self.show_about {
            return;
        }
        let mut open = self.show_about;
        let mut cancelled = false;
        egui::Window::new("About BetterWinRAR")
            .open(&mut open)
            .resizable(false)
            .default_width(520.0)
            .show(ctx, |ui| {
                ui.heading(format!("BetterWinRAR {}", env!("CARGO_PKG_VERSION")));
                ui.label("A faster WinRAR alternative. Single portable .exe, pure-Rust archive engine — ZIP, 7z, TAR and friends need no installation and no runtime.");
                ui.separator();
                for line in [
                    "Shortcuts: Ctrl+O open · Ctrl+E extract to... · Ctrl+A select all shown · F5 refresh · Esc cancel job",
                    "Double-click an entry to extract it to a temp folder and open it.",
                    "Right-click entries for Extract selected here / Copy name.",
                    "Smart extraction unwraps a lone top-level folder. Extraction refuses up-front when free disk space is too low.",
                    "RAR creation is intentionally not supported: the RAR format and its compressor are proprietary (UnRAR is extraction-only). Create ZIP or 7z instead. RAR extraction uses the free 7-Zip engine when present.",
                    "BetterWinRAR is not affiliated with RARLAB / WinRAR. Inspired features: WinRAR (volumes, passwords, comments), 7-Zip & NanaZip (codecs, modern UX), PeaZip (filter, hash, convert, split/join, portable), Ziplark (missing-volume naming, verify-without-writing), HatchZip (low-space pre-check).",
                ] {
                    ui.label(line);
                    ui.add_space(4.0);
                }
                // ---- updates (GitHub Releases) ----
                ui.separator();
                let upd = self.update_state.clone();
                match &upd {
                    UpdateState::Idle => {
                        if ui.button("Check for updates").clicked() {
                            self.check_for_updates(true);
                        }
                    }
                    UpdateState::Checking => {
                        ui.label("Checking for updates…");
                    }
                    UpdateState::UpToDate => {
                        ui.label(
                            RichText::new(format!(
                                "You're up to date (v{}).",
                                env!("CARGO_PKG_VERSION")
                            ))
                            .color(ui.visuals().weak_text_color()),
                        );
                        if ui.button("Check again").clicked() {
                            self.check_for_updates(true);
                        }
                    }
                    UpdateState::Available(rel) => {
                        ui.label(
                            RichText::new(format!("Version {} is available.", rel.version))
                                .strong()
                                .color(ui.visuals().selection.bg_fill),
                        );
                        if !rel.notes.is_empty() {
                            egui::ScrollArea::vertical().max_height(110.0).show(ui, |ui| {
                                ui.label(RichText::new(&rel.notes).small());
                            });
                        }
                        if ui.button(format!("Download & install v{}", rel.version)).clicked() {
                            self.download_update();
                        }
                    }
                    UpdateState::Downloading { done, total } => {
                        let frac = if *total > 0 {
                            *done as f32 / *total as f32
                        } else {
                            0.0
                        };
                        ui.add(
                            egui::ProgressBar::new(frac).desired_width(460.0).text(format!(
                                "{:.1} MB / {:.1} MB",
                                *done as f64 / 1_000_000.0,
                                *total as f64 / 1_000_000.0
                            )),
                        );
                        ui.label("Downloading update…");
                    }
                    UpdateState::Failed(msg) => {
                        ui.label(RichText::new(msg.clone()).color(Color32::from_rgb(235, 120, 120)));
                        if ui.button("Check for updates").clicked() {
                            self.check_for_updates(true);
                        }
                        if self.update_release.is_some() && ui.button("Retry download").clicked() {
                            self.download_update();
                        }
                    }
                }
                if ui.button("Close").clicked() {
                    cancelled = true;
                }
            });
        self.show_about = open && !cancelled;
    }
}

#[cfg(test)]
mod preview_pw_tests {
    use super::*;

    #[test]
    fn classifier_recognizes_password_failures() {
        let f = BetterWinRarApp::looks_like_password_failure;
        assert!(f("Wrong password", false, false, ArchiveKind::External));
        assert!(f(
            "7-Zip extraction failed:\nERROR: Wrong password : pic.png",
            false,
            false,
            ArchiveKind::External
        ));
        assert!(f("password required", false, false, ArchiveKind::SevenZ));
        assert!(f("Cannot open 7z archive: Data Error", false, false, ArchiveKind::SevenZ));
        assert!(f("Entry not found in archive: pic.png", true, false, ArchiveKind::Zip));
        assert!(f("Entry not found in archive: pic.png", false, false, ArchiveKind::SevenZ));
        assert!(f("Entry not found in archive: pic.png", false, false, ArchiveKind::External));
    }

    #[test]
    fn classifier_rejects_other_failures() {
        let f = BetterWinRarApp::looks_like_password_failure;
        assert!(!f("cannot decode image: format error", false, false, ArchiveKind::Zip));
        assert!(!f("Entry not found in archive: x", false, false, ArchiveKind::Tar));
        assert!(!f("unsupported codec", true, true, ArchiveKind::Zip));
        assert!(!f("Cannot open ZIP archive: invalid Zip archive", false, false, ArchiveKind::Zip));
    }
}

#[cfg(all(test, windows))]
mod ole_tests {
    use super::*;
    use windows_sys::Win32::System::Com::{FORMATETC, STGMEDIUM};
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};

    #[test]
    fn data_object_get_data_roundtrip() {
        let obj = Box::new(super::DropDataObject {
            vtbl: &super::DATA_OBJECT_VTBL,
            ref_count: std::sync::atomic::AtomicU32::new(1),
            files: vec![PathBuf::from(r"C:\a.txt"), PathBuf::from(r"C:\bb.txt")],
        });
        let raw = Box::into_raw(obj) as *mut std::ffi::c_void;
        // COM layout: the vtable pointer MUST be the very first word, or
        // ole32 dereferences garbage in DoDragDrop (missing #[repr(C)]).
        let first_word = unsafe { *(raw as *const *const super::DataObjectVtbl) };
        assert!(std::ptr::eq(first_word, &super::DATA_OBJECT_VTBL));
        let vt = unsafe { &*(*(raw as *const super::DropDataObject)).vtbl };
        let fmt = FORMATETC { cfFormat: 15, ptd: std::ptr::null_mut(), dwAspect: 1, lindex: -1, tymed: 1 };
        assert_eq!(unsafe { (vt.query_get_data)(raw, &fmt) }, 0);
        let mut bad = fmt;
        bad.cfFormat = 1;
        assert_ne!(unsafe { (vt.query_get_data)(raw, &bad) }, 0);
        let mut medium: STGMEDIUM = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { (vt.get_data)(raw, &fmt, &mut medium) }, 0);
        assert_eq!(medium.tymed, 1);
        let hglob = unsafe { medium.u.hGlobal };
        assert!(!hglob.is_null());
        let size = unsafe { GlobalSize(hglob) };
        let ptr = unsafe { GlobalLock(hglob) };
        assert!(!ptr.is_null());
        let mut bytes = vec![0u8; size];
        unsafe {
            std::ptr::copy_nonoverlapping(ptr as *const u8, bytes.as_mut_ptr(), size);
        }
        unsafe { GlobalUnlock(hglob); }
        let _ = unsafe { windows_sys::Win32::Foundation::GlobalFree(hglob) };
        assert_eq!(u32::from_le_bytes(bytes[0..4].try_into().unwrap()), 20);
        assert_eq!(u32::from_le_bytes(bytes[16..20].try_into().unwrap()), 1);
        let units: Vec<u16> = bytes[20..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let text = String::from_utf16_lossy(&units);
        assert!(text.contains("C:\\a.txt"), "got: {text:?}");
        assert!(text.contains("C:\\bb.txt"), "got: {text:?}");
        // EnumFormatEtc yields exactly one FORMATETC
        let mut enum_raw: *mut std::ffi::c_void = std::ptr::null_mut();
        assert_eq!(unsafe { (vt.enum_format_etc)(raw, 1, &mut enum_raw) }, 0);
        assert!(!enum_raw.is_null());
        let evt = unsafe { &*(*(enum_raw as *const super::EnumFormatsImpl)).vtbl };
        let mut out_fmt = FORMATETC { cfFormat: 0, ptd: std::ptr::null_mut(), dwAspect: 0, lindex: 0, tymed: 0 };
        let mut fetched: u32 = 0;
        assert_eq!(unsafe { (evt.next)(enum_raw, 1, &mut out_fmt, &mut fetched) }, 0);
        assert_eq!(fetched, 1);
        assert_eq!(out_fmt.cfFormat, 15);
        assert_eq!(unsafe { (evt.next)(enum_raw, 1, &mut out_fmt, &mut fetched) }, 1);
        unsafe { (evt.release)(enum_raw) };
        unsafe { (vt.release)(raw) };
    }

    #[test]
    fn dropfiles_bytes_layout() {
        let bytes = super::build_dropfiles_bytes(&[PathBuf::from(r"C:\x.txt")]);
        assert_eq!(bytes.len(), 20 + (8 + 1) * 2 + 2);
        assert_eq!(u32::from_le_bytes(bytes[0..4].try_into().unwrap()), 20);
        assert_eq!(u32::from_le_bytes(bytes[16..20].try_into().unwrap()), 1);
    }
}

#[cfg(all(test, windows))]
mod mf_tests {
    use super::*;

    #[test]
    fn nv12_frame_converts() {
        // 2x2 NV12, stride 2: Y plane [128, 100, 60, 200], UV plane one pair (U=90, V=200)
        // BT.601 limited: check greenish/reddish sanity rather than exact values.
        let mut src = vec![0u8; 2 * 2 + 2 * 1];
        src[0..4].copy_from_slice(&[128u8, 100, 60, 200]);
        src[4] = 90; // U
        src[5] = 200; // V
        let out = mf_frame_to_rgba(&src, &MF::MFVideoFormat_NV12, 2, 2, 2, 2, 2).unwrap();
        assert_eq!(out.len(), 16);
        // first pixel: Y=128,U=90,V=200 -> strongly red-dominant (BT.601)
        assert!(out[0] > 180, "r={}", out[0]);
        assert!(out[0] > out[2], "r={} b={}", out[0], out[2]);
        // alpha always opaque
        assert!(out[3] == 255 && out[7] == 255 && out[11] == 255 && out[15] == 255);
    }

    #[test]
    fn rgb32_bottom_up_and_scale() {
        // 2x2 RGB32 bottom-up (stride -8): rows in buffer are [bottom, top].
        // top row pixels (B,G,R,A): red, green ; bottom row: blue, white
        let px = |b: u8, g: u8, r: u8| [b, g, r, 255u8];
        let mut src = Vec::new();
        src.extend_from_slice(&px(255, 0, 0)); // bottom-left blue (B=255)
        src.extend_from_slice(&px(255, 255, 255)); // bottom-right white
        src.extend_from_slice(&px(0, 0, 255)); // top-left red
        src.extend_from_slice(&px(0, 255, 0)); // top-right green
        let out = mf_frame_to_rgba(&src, &MF::MFVideoFormat_RGB32, 2, 2, -8, 2, 2).unwrap();
        assert_eq!(&out[0..4], &[255, 0, 0, 255]); // top-left = red (R,G,B,A)
        assert_eq!(&out[4..8], &[0, 255, 0, 255]); // top-right = green
        assert_eq!(&out[8..12], &[0, 0, 255, 255]); // bottom-left = blue
        assert_eq!(&out[12..16], &[255, 255, 255, 255]);
        // scaled 4x4: quadrant colours preserved at corners
        let big = mf_frame_to_rgba(&src, &MF::MFVideoFormat_RGB32, 2, 2, -8, 4, 4).unwrap();
        assert_eq!(&big[0..4], &[255, 0, 0, 255]);
        assert_eq!(&big[60..64], &[255, 255, 255, 255]);
    }

    #[test]
    fn yuy2_frame_converts() {
        // 2x1 YUY2: Y0=128 U=90 Y1=128 V=200, stride 4
        let src = vec![128u8, 90, 128, 200];
        let out = mf_frame_to_rgba(&src, &MF::MFVideoFormat_YUY2, 2, 1, 4, 2, 1).unwrap();
        assert_eq!(out.len(), 8);
        assert_eq!(&out[0..4], &out[4..8]); // same Y/U/V -> same colour
        assert!(out[0] > out[2]); // V-heavy chroma -> red dominant
    }

    #[test]
    fn audio_normalize_mono_resample() {
        // mono 24kHz -> stereo 48kHz doubles frame count, duplicates channels
        let mono: Vec<i16> = (0..24).map(|i| i as i16 * 100).collect();
        let out = mf_normalize_to_stereo48(&mono, 1, 24_000);
        assert_eq!(out.len(), 48 * 2);
        assert_eq!(out[0], out[1]);
        assert_eq!(out[0], 0);
    }

    /// Live MF check against real fixtures (skipped unless env vars point at
    /// extracted sample files). Run with:
    ///   set BWR_MF_TEST_MP4=...mp4 & set BWR_MF_TEST_M4A=...m4a & cargo test mf_live
    #[test]
    fn mf_live_fixture_decode() {
        if let Ok(mp4) = std::env::var("BWR_MF_TEST_MP4") {
            let p = PathBuf::from(&mp4);
            if p.is_file() {
                let info = mf_probe(&p).expect("MF probe of mp4 fixture");
                assert!(info.width > 0 && info.height > 0, "mp4 dims {}x{}", info.width, info.height);
                assert!(info.duration_secs.map(|d| d > 0.0).unwrap_or(false));
                let (bytes, w, h) = mf_extract_frame(&p, 0.0).expect("MF extract frame");
                assert!(w > 0 && h > 0);
                assert_eq!(bytes.len(), (w * h * 4) as usize);
                assert!(bytes.iter().any(|b| *b != 0), "frame should not be all zero");
            }
        }
        if let Ok(m4a) = std::env::var("BWR_MF_TEST_M4A") {
            let p = PathBuf::from(&m4a);
            if p.is_file() {
                let wav = std::env::temp_dir().join("bwr-mf-test-decoded.wav");
                assert!(mf_decode_audio_to_wav(&p, &wav), "MF decode m4a to wav");
                let meta = std::fs::metadata(&wav).expect("wav meta");
                assert!(meta.len() > 1024, "wav too small: {}", meta.len());
                let _ = std::fs::remove_file(&wav);
            }
        }
    }

    #[test]
    fn mf_live_seek_stream() {
        let Ok(mp4) = std::env::var("BWR_MF_TEST_MP4") else { return };
        let p = PathBuf::from(&mp4);
        if !p.is_file() {
            return;
        }
        let info = mf_probe(&p).expect("probe");
        let dur = info.duration_secs.expect("duration");
        if dur < 2.0 {
            return;
        }
        let (w, h) = (info.width, info.height);
        let offset = dur * 0.7;
        let (tx, rx) = mpsc::sync_channel::<VideoMsg>(8);
        let path2 = p.clone();
        std::thread::spawn(move || mf_stream_video(&path2, offset, w, h, &tx));
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut frames = 0u32;
        let mut ended = false;
        while Instant::now() < deadline {
            match rx.recv_timeout(Duration::from_secs(5)) {
                Ok(VideoMsg::Frame(b)) => {
                    assert_eq!(b.len(), (w * h * 4) as usize);
                    frames += 1;
                }
                Ok(VideoMsg::Ended) => {
                    ended = true;
                    break;
                }
                Err(_) => break,
            }
        }
        ole_log(&format!("mf_live_seek_stream offset={offset:.2} frames={frames} ended={ended}"));
        assert!(frames >= 5, "seek stream should deliver frames after offset, got {frames} (ended={ended})");
    }
}

#[cfg(test)]
mod update_tests {
    use super::*;

    #[test]
    fn version_compare() {
        assert!(version_is_newer("1.1.0", "1.0.0"));
        assert!(version_is_newer("v1.10.0", "1.9.9"));
        assert!(version_is_newer("2.0", "1.99.99"));
        assert!(!version_is_newer("1.1.0", "1.1.0"));
        assert!(!version_is_newer("1.0.9", "1.1.0"));
        assert!(!version_is_newer("1.1", "1.1.0"));
    }

    #[test]
    fn parse_release_json() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{
                "tag_name": "v1.2.3",
                "body": "Bug fixes",
                "assets": [
                    {"name": "SHA256SUMS.txt", "browser_download_url": "https://x/SHA256SUMS.txt"},
                    {"name": "betterwinrar.exe", "browser_download_url": "https://x/betterwinrar.exe", "digest": "sha256:ABC123"}
                ]
            }"#,
        )
        .unwrap();
        let rel = parse_github_release(&v).unwrap();
        assert_eq!(rel.version, "1.2.3");
        assert_eq!(rel.notes, "Bug fixes");
        assert_eq!(rel.exe_url, "https://x/betterwinrar.exe");
        assert_eq!(rel.sha256.as_deref(), Some("abc123"));
        assert_eq!(rel.sums_url.as_deref(), Some("https://x/SHA256SUMS.txt"));
    }

    #[test]
    fn mock_download_verifies() {
        // Live mock-server test: set BWR_MF_TEST_UPDATE=1 and
        // BETTERWINRAR_UPDATE_API=http://127.0.0.1:<port>/latest.json with a
        // local server serving a v9.9.9 release (see update_tests docs in README).
        if std::env::var("BWR_MF_TEST_UPDATE").ok().as_deref() != Some("1") {
            return;
        }
        let rel = fetch_latest_release().expect("fetch mock release");
        assert_eq!(rel.version, "9.9.9");
        let (tx, _rx) = mpsc::channel::<UpdateMsg>();
        let dest = download_update_file(&tx, &rel).expect("download mock update");
        assert!(dest.is_file());
        let hashes = hash_file(&dest).expect("hash download");
        // Mock release has no asset digest: the expected hash must have
        // come from SHA256SUMS.txt (download_update_file verifies against it).
        let sums_url = rel.sums_url.clone().expect("sums url");
        let sums_text = ureq::get(&sums_url)
            .set("User-Agent", "BetterWinRAR updater")
            .call()
            .expect("fetch sums")
            .into_string()
            .expect("sums body");
        assert_eq!(
            parse_sha256_sums(&sums_text, "betterwinrar.exe").as_deref(),
            Some(hashes.sha256.as_str())
        );
    }

    #[test]
    fn live_fetch_latest() {
        if std::env::var("BWR_MF_TEST_UPDATE_LIVE").ok().as_deref() != Some("1") {
            return;
        }
        let t0 = Instant::now();
        let r = fetch_latest_release();
        println!("live fetch in {:?}: {:?}", t0.elapsed(), r);
        assert!(r.is_ok(), "live fetch failed: {:?}", r.err());
    }

    #[test]
    fn parse_atom_feed() {
        let atom = r#"<?xml version="1.0"?><feed><entry>
            <id>tag:github.com,2008:Repository/1/v1.2.0</id>
            <link rel="alternate" href="https://github.com/o/r/releases/tag/v1.2.0"/>
            <title>BetterWinRAR v1.2.0</title>
            <content type="html">&lt;p&gt;Hello &lt;strong&gt;world&lt;/strong&gt;&lt;/p&gt;</content>
        </entry></feed>"#;
        let rel = parse_atom_latest(atom, "o/r").unwrap();
        assert_eq!(rel.version, "1.2.0");
        assert_eq!(rel.notes, "Hello world");
        assert_eq!(
            rel.exe_url,
            "https://github.com/o/r/releases/download/v1.2.0/betterwinrar.exe"
        );
        assert!(rel.sums_url.unwrap().ends_with("SHA256SUMS.txt"));
    }

    #[test]
    fn parse_sums_file() {
        let text = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  betterwinrar.exe\nabc  other.bin\n";
        assert_eq!(
            parse_sha256_sums(text, "betterwinrar.exe").as_deref(),
            Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")
        );
        assert_eq!(parse_sha256_sums(text, "missing.exe"), None);
    }
}
