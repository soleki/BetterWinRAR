#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod app;
mod archive;
mod explorer;
mod theme;

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use archive::*;
use app::BetterWinRarApp;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // GUI launches (no args, or a single archive/file path from Explorer
    // association / drag-drop) must never open a console window. CLI
    // subcommands re-attach to the parent terminal so their output shows.
    let console_attached = if first_arg_is_cli(&args) {
        attach_parent_console()
    } else {
        false
    };
    if args.is_empty() {
        launch_gui(None, false);
        return;
    }
    match args[0].as_str() {
        "--help" | "-h" | "help" => {
            print_help();
        }
        "--extract-here" => {
            let parsed = parse_args(&args[1..]);
            std::process::exit(cmd_extract_here(&parsed));
        }
        "--extract-to-folder" => {
            let parsed = parse_args(&args[1..]);
            std::process::exit(cmd_extract_to_folder(&parsed));
        }
        "--compress-zip-here" => {
            let parsed = parse_args(&args[1..]);
            std::process::exit(cmd_compress_zip_here(&parsed, console_attached));
        }
        "--compress-email-here" => {
            let parsed = parse_args(&args[1..]);
            std::process::exit(cmd_compress_email(&parsed, console_attached, false));
        }
        "--compress-zip-email-here" => {
            let parsed = parse_args(&args[1..]);
            std::process::exit(cmd_compress_email(&parsed, console_attached, true));
        }
        "--extract-dialog" => {
            let parsed = parse_args(&args[1..]);
            let path_str = need_pos(&parsed, 0, "Usage: betterwinrar --extract-dialog <archive>");
            let p = PathBuf::from(path_str);
            if !p.is_file() {
                verb_error(console_attached, &format!("Not found: {}", p.display()));
                std::process::exit(2);
            }
            launch_gui(Some(p), true);
        }
        "--install-explorer-menu" => {
            let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("betterwinrar.exe"));
            std::process::exit(match explorer::install(&exe) {
                Ok(m) => {
                    use std::io::Write;
                    let _ = writeln!(std::io::stdout(), "{m}");
                    0
                }
                Err(e) => {
                    use std::io::Write;
                    let _ = writeln!(std::io::stderr(), "Error: {e}");
                    1
                }
            });
        }
        "--remove-explorer-menu" => {
            std::process::exit(match explorer::remove() {
                Ok(m) => {
                    use std::io::Write;
                    let _ = writeln!(std::io::stdout(), "{m}");
                    0
                }
                Err(e) => {
                    use std::io::Write;
                    let _ = writeln!(std::io::stderr(), "Error: {e}");
                    1
                }
            });
        }
        "list" | "ls" => std::process::exit(cmd_list(&parse_args(&args[1..]))),
        "test" | "t" => std::process::exit(cmd_test(&parse_args(&args[1..]))),
        "extract" | "x" => std::process::exit(cmd_extract(&parse_args(&args[1..]))),
        "create" | "add" | "a" => std::process::exit(cmd_create(&parse_args(&args[1..]))),
        "hash" => std::process::exit(cmd_hash(&parse_args(&args[1..]))),
        "split" => std::process::exit(cmd_split(&parse_args(&args[1..]))),
        "join" => std::process::exit(cmd_join(&parse_args(&args[1..]))),
        "bench" => std::process::exit(cmd_bench()),
        other => {
            let p = PathBuf::from(other);
            if p.exists() {
                // Files AND folders: archives open in the GUI, anything
                // else (incl. folders from the "Add to archive..." verb)
                // opens the create dialog.
                launch_gui(Some(p), false);
            } else {
                eprintln!("Unknown command: {other}\n");
                print_help();
                std::process::exit(2);
            }
        }
    }
}

fn first_arg_is_cli(args: &[String]) -> bool {
    matches!(
        args.first().map(|s| s.as_str()),
        Some(
            "--help" | "-h" | "help" | "--extract-here" | "--extract-to-folder"
                | "--compress-zip-here" | "--compress-email-here" | "--compress-zip-email-here"
                | "--extract-dialog"
                | "--install-explorer-menu" | "--remove-explorer-menu"
                | "list" | "ls" | "test" | "t"
                | "extract" | "x" | "create" | "add" | "a" | "hash" | "split" | "join"
                | "bench"
        )
    )
}

#[cfg(windows)]
fn attach_parent_console() -> bool {
    // ATTACH_PARENT_PROCESS: borrow the launching terminal's console so
    // CLI output is visible. False when launched from Explorer (no
    // console to attach to) - callers then report errors via dialog.
    unsafe {
        windows_sys::Win32::System::Console::AttachConsole(
            windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS,
        ) != 0
    }
}

#[cfg(not(windows))]
fn attach_parent_console() -> bool {
    true
}

/// Report a verb failure: to stderr when we have a console, otherwise as
/// a dialog (Explorer launches have nowhere else to show it - silent
/// failure is why "nothing happens" bugs go unnoticed).
fn verb_error(console_attached: bool, msg: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "{msg}");
    if !console_attached {
        message_box("BetterWinRAR", msg);
    }
}

#[cfg(windows)]
fn message_box(title: &str, msg: &str) {
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }
    unsafe {
        let _ = windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW(
            std::ptr::null_mut(),
            wide(msg).as_ptr(),
            wide(title).as_ptr(),
            windows_sys::Win32::UI::WindowsAndMessaging::MB_OK
                | windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONERROR,
        );
    }
}

#[cfg(not(windows))]
fn message_box(_title: &str, _msg: &str) {}

fn print_help() {
    println!(
        "BetterWinRAR {} — archive manager\n\
\n\
USAGE\n\
  betterwinrar                     Open the GUI\n\
  betterwinrar <archive>           Open an archive in the GUI\n\
\n\
  betterwinrar list <archive> [--password PW]\n\
  betterwinrar test <archive> [--password PW]\n\
  betterwinrar extract <archive> [dest] [--password PW] [--smart] [--skip-existing]\n\
  betterwinrar create <dest.zip|dest.7z|dest.tar.gz...> <inputs...> [--level 0-9] [--password PW] [--comment TEXT]\n\
  betterwinrar hash <file>\n\
  betterwinrar split <file> <part-size-MB>\n\
  betterwinrar join <first-part.001> [dest]\n\
  betterwinrar bench\n\
  betterwinrar --extract-here <archive>   (used by the Explorer right-click menu)\n\
  betterwinrar --compress-zip-here <file-or-folder>\n\
  betterwinrar --compress-email-here <file-or-folder>   (compress + attach to new mail)\n\
  betterwinrar --extract-dialog <archive>   (open archive with Extract dialog)\n\
  betterwinrar --install-explorer-menu / --remove-explorer-menu\n\
\n\
Formats built in: ZIP, 7z, TAR, TAR.GZ, TAR.BZ2, TAR.XZ, TAR.ZST, GZ, BZ2, XZ, ZST.\n\
RAR / ISO / CAB / multi-volume are handled through a 7-Zip engine (7z.exe) when found\n\
(near the exe, on PATH, or in Program Files\\7-Zip). Set BETTERWINRAR_7Z to override.",
        env!("CARGO_PKG_VERSION")
    );
}

/// Logical position near the current cursor, clamped inside its
/// monitor's work area. Used so Explorer launches open where the
/// user just right-clicked instead of on the primary display.
#[cfg(windows)]
fn cursor_launch_position() -> Option<[f32; 2]> {
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows_sys::Win32::UI::HiDpi::GetDpiForMonitor;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let mut pt = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
    if unsafe { GetCursorPos(&mut pt) } == 0 {
        return None;
    }
    let mon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    if mon.is_null() {
        return None;
    }
    let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
    unsafe {
        let _ = GetDpiForMonitor(mon, 0, &mut dpi_x, &mut dpi_y);
    }
    let scale = (dpi_x.max(1) as f32) / 96.0;
    let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    if unsafe { GetMonitorInfoW(mon, &mut info) } == 0 {
        return None;
    }
    let work = info.rcWork;
    let (l, t, r, b) = (
        work.left as f32 / scale,
        work.top as f32 / scale,
        work.right as f32 / scale,
        work.bottom as f32 / scale,
    );
    // Anchor at the cursor (slightly offset), but keep the whole
    // default 1180x760 window inside the work area when it fits.
    let cx = pt.x as f32 / scale + 10.0;
    let cy = pt.y as f32 / scale + 10.0;
    let x = cx.clamp(l + 8.0, (r - 1180.0).max(l + 8.0));
    let y = cy.clamp(t + 8.0, (b - 760.0).max(t + 8.0));
    Some([x, y])
}

#[cfg(not(windows))]
fn cursor_launch_position() -> Option<[f32; 2]> {
    None
}

fn embedded_window_icon() -> Option<egui::IconData> {
    use std::io::Cursor as IoCursor;
    let img = image::ImageReader::new(IoCursor::new(
        include_bytes!("../assets/betterwinrar.ico").as_slice(),
    ))
    .with_guessed_format()
    .ok()?
    .decode()
    .ok()?;
    let img = if img.width().max(img.height()) > 256 {
        img.thumbnail(256, 256)
    } else {
        img
    };
    let (width, height) = (img.width(), img.height());
    Some(egui::IconData {
        rgba: img.into_rgba8().into_raw(),
        width,
        height,
    })
}

fn launch_gui(initial: Option<PathBuf>, extract_dialog: bool) {
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1180.0, 760.0])
        .with_min_inner_size([900.0, 560.0])
        .with_title("BetterWinRAR")
        .with_decorations(false);
    // Window/taskbar/Alt-Tab icon (the EXE resource icon from build.rs
    // covers Explorer; this covers the running window itself).
    if let Some(icon) = embedded_window_icon() {
        viewport = viewport.with_icon(icon);
    }
    // Explorer launches (file associations / right-click verbs): open
    // the window near the cursor, on the cursor's monitor. Otherwise
    // eframe puts it on the primary display and the verb looks like
    // it did nothing when Explorer is on a secondary monitor.
    #[cfg(windows)]
    if initial.is_some() {
        if let Some(pos) = cursor_launch_position() {
            viewport = viewport.with_position(pos);
        }
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    let result = eframe::run_native(
        "BetterWinRAR",
        options,
        Box::new(move |cc| Ok(Box::new(BetterWinRarApp::new(cc, initial, extract_dialog)))),
    );
    if let Err(e) = result {
        eprintln!("Failed to start BetterWinRAR: {e}");
        std::process::exit(1);
    }
}

// ---------------------------------------------------------------------------
// tiny CLI parser (no clap dependency: same feature set, smaller binary)
// ---------------------------------------------------------------------------

struct CliParsed {
    pos: Vec<String>,
    password: Option<String>,
    level: Option<u8>,
    comment: String,
    smart: bool,
    skip_existing: bool,
}

fn parse_args(args: &[String]) -> CliParsed {
    let mut out = CliParsed {
        pos: Vec::new(),
        password: None,
        level: None,
        comment: String::new(),
        smart: false,
        skip_existing: false,
    };
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        let take_value = |i: &mut usize| -> String {
            if *i + 1 < args.len() {
                *i += 1;
                args[*i].clone()
            } else {
                String::new()
            }
        };
        if a == "--password" {
            out.password = Some(take_value(&mut i));
        } else if let Some(v) = a.strip_prefix("--password=") {
            out.password = Some(v.to_string());
        } else if a == "--level" {
            out.level = take_value(&mut i).parse().ok();
        } else if let Some(v) = a.strip_prefix("--level=") {
            out.level = v.parse().ok();
        } else if a == "--comment" {
            out.comment = take_value(&mut i);
        } else if a == "--smart" {
            out.smart = true;
        } else if a == "--skip-existing" {
            out.skip_existing = true;
        } else if a.starts_with("--") {
            // unknown flag: skip its value if the next token isn't a flag/path we need
            // (conservative: just skip the flag itself)
        } else {
            out.pos.push(a.clone());
        }
        i += 1;
    }
    out
}

fn cli_progress() -> impl FnMut(ProgressEvent) {
    let mut last_pct = -1i32;
    move |ev: ProgressEvent| {
        let pct = if ev.total > 0 {
            ((ev.done as f64 / ev.total as f64) * 100.0) as i32
        } else {
            -1
        };
        if pct != last_pct || ev.total == 0 {
            last_pct = pct;
            // Ignore write errors: headless Explorer-verb launches may
            // have no valid std handles, and eprint! would panic there.
            use std::io::Write;
            let mut err = std::io::stderr();
            if ev.total > 0 {
                let _ = write!(err, "\r{} {} — {} ", pct, "%", ev.current);
            } else {
                let _ = write!(err, "\r{}", ev.current);
            }
            let _ = err.flush();
        }
    }
}

fn need_pos<'a>(parsed: &'a CliParsed, idx: usize, usage: &str) -> &'a String {
    match parsed.pos.get(idx) {
        Some(s) => s,
        None => {
            eprintln!("{usage}");
            std::process::exit(2);
        }
    }
}

fn cmd_list(parsed: &CliParsed) -> i32 {
    let archive = need_pos(parsed, 0, "Usage: betterwinrar list <archive> [--password PW]");
    match list_entries(Path::new(archive), parsed.password.as_deref()) {
        Ok(entries) => {
            println!(
                "{:>12} {:>12}  {:<16} {:<10} {}",
                "Size", "Packed", "Modified", "CRC32", "Name"
            );
            let (mut tsize, mut tpacked) = (0u64, 0u64);
            for e in &entries {
                tsize += e.size;
                tpacked += e.packed;
                println!(
                    "{:>12} {:>12}  {:<16} {:<10} {}",
                    if e.is_dir { "-".to_string() } else { format_bytes(e.size) },
                    if e.packed > 0 { format_bytes(e.packed) } else { "-".into() },
                    e.modified.map(format_epoch).unwrap_or_else(|| "-".into()),
                    e.crc.map(|c| format!("{c:08X}")).unwrap_or_else(|| "-".into()),
                    e.name
                );
            }
            println!("\n{} entries — {} uncompressed", entries.len(), format_bytes(tsize));
            let _ = tpacked;
            0
        }
        Err(e) => {
            eprintln!("Error: {e}");
            1
        }
    }
}

/// Archive file stem for smart destination folders:
/// `movie.part2.rar` -> `movie`, `a.tar.gz` -> `a`, `x.zip` -> `x`.
fn archive_stem(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let lower = name.to_lowercase();
    for suf in [".tar.gz", ".tar.bz2", ".tar.xz", ".tar.zst"] {
        if let Some(s) = lower.strip_suffix(suf) {
            return name[..s.len()].to_string();
        }
    }
    if let Some(pos) = lower.find(".part") {
        return name[..pos].to_string();
    }
    let mut stem = name.as_str();
    if let Some(pos) = lower.rfind('.') {
        let tail = &lower[pos + 1..];
        if tail.len() == 3 && tail.chars().all(|c| c.is_ascii_digit()) {
            stem = &name[..pos];
        }
    }
    Path::new(stem)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| stem.to_string())
}

fn cmd_extract_to_folder(parsed: &CliParsed) -> i32 {
    let archive_str = need_pos(parsed, 0, "Usage: betterwinrar --extract-to-folder <archive>");
    let archive = Path::new(archive_str);
    let parent = archive.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."));
    let dest = parent.join(archive_stem(archive));
    if dest.is_file() {
        eprintln!("{} exists and is a file - refusing to extract into it.", dest.display());
        return 1;
    }
    run_extract(archive, &dest, parsed.password.clone(), true, OverwritePolicy::Overwrite)
}

/// `<name>.zip` next to the selection, or `<name> (1).zip`, `(2)`, ...
/// when earlier names are taken. None when no free name was found.
fn unique_zip_dest(path: &Path) -> Option<PathBuf> {
    let dest = path.with_extension("zip");
    if !dest.exists() {
        return Some(dest);
    }
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "archive".to_string());
    let parent = path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    for i in 1..1000 {
        let cand = parent.join(format!("{stem} ({i}).zip"));
        if !cand.exists() {
            return Some(cand);
        }
    }
    None
}

/// WinRAR's "Compress and email..." / "Compress to ... and email":
/// create a ZIP (in temp, or beside the selection when `beside`) and
/// open the mail composer with it attached.
fn cmd_compress_email(parsed: &CliParsed, console_attached: bool, beside: bool) -> i32 {
    let path_str = need_pos(
        parsed,
        0,
        "Usage: betterwinrar --compress-email-here <file-or-folder>",
    );
    let path = Path::new(path_str);
    if !path.exists() {
        verb_error(console_attached, &format!("Not found: {}", path.display()));
        return 2;
    }
    let dest = if beside {
        match unique_zip_dest(path) {
            Some(d) => d,
            None => {
                verb_error(
                    console_attached,
                    "Could not find a free ZIP file name next to the selection.",
                );
                return 1;
            }
        }
    } else {
        let dir = temp_root().join("betterwinrar-email");
        if let Err(e) = std::fs::create_dir_all(&dir) {
            verb_error(
                console_attached,
                &format!("Cannot create {}: {e}", dir.display()),
            );
            return 1;
        }
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "archive".to_string());
        dir.join(format!("{stem}.zip"))
    };
    let opts = CreateOptions {
        format: CreateFormat::Zip,
        level: 5,
        password: parsed.password.clone(),
        comment: String::new(),
    };
    let cancel = AtomicBool::new(false);
    let mut prog = cli_progress();
    match create_archive(&[path.to_path_buf()], &dest, &opts, &cancel, &mut prog) {
        Ok(rep) => {
            use std::io::Write;
            let _ = writeln!(std::io::stderr(), "");
            let _ = writeln!(
                std::io::stdout(),
                "Created {} ({}, {} in)",
                dest.display(),
                format_bytes(rep.bytes_out),
                format_bytes(rep.bytes_in)
            );
        }
        Err(e) => {
            use std::io::Write;
            let _ = writeln!(std::io::stderr(), "");
            verb_error(console_attached, &format!("Error creating {}: {e}", dest.display()));
            if !beside {
                let _ = std::fs::remove_file(&dest);
            }
            return 1;
        }
    }
    let subject = dest
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "archive.zip".to_string());
    match explorer::send_email_with_attachment(&dest, &subject) {
        Ok(()) => {
            use std::io::Write;
            let _ = writeln!(std::io::stdout(), "Opened email with {} attached.", dest.display());
            if !beside {
                let _ = std::fs::remove_file(&dest);
            }
            0
        }
        Err(e) => {
            verb_error(
                console_attached,
                &format!("Created {} but email failed: {e}", dest.display()),
            );
            if !beside {
                let _ = std::fs::remove_file(&dest);
            }
            1
        }
    }
}

fn cmd_compress_zip_here(parsed: &CliParsed, console_attached: bool) -> i32 {
    let path_str = need_pos(parsed, 0, "Usage: betterwinrar --compress-zip-here <file-or-folder>");
    let path = Path::new(path_str);
    if !path.exists() {
        verb_error(console_attached, &format!("Not found: {}", path.display()));
        return 2;
    }
    // WinRAR's Add-to-"<name>.rar" equivalent (ZIP instead of proprietary RAR):
    // telegram -> telegram.zip next to the selection. If that name is
    // taken, fall back to "telegram (1).zip" etc. instead of silently
    // doing nothing.
    let dest = match unique_zip_dest(path) {
        Some(d) => d,
        None => {
            verb_error(
                console_attached,
                "Could not find a free ZIP file name next to the selection.",
            );
            return 1;
        }
    };
    let opts = CreateOptions {
        format: CreateFormat::Zip,
        level: 5,
        password: parsed.password.clone(),
        comment: String::new(),
    };
    let cancel = AtomicBool::new(false);
    let mut prog = cli_progress();
    match create_archive(&[path.to_path_buf()], &dest, &opts, &cancel, &mut prog) {
        Ok(rep) => {
            use std::io::Write;
            let _ = writeln!(std::io::stderr(), "");
            let _ = writeln!(
                std::io::stdout(),
                "Created {} ({}, {} in)",
                dest.display(),
                format_bytes(rep.bytes_out),
                format_bytes(rep.bytes_in)
            );
            0
        }
        Err(e) => {
            use std::io::Write;
            let _ = writeln!(std::io::stderr(), "");
            verb_error(console_attached, &format!("Error creating {}: {e}", dest.display()));
            1
        }
    }
}

fn cmd_extract_here(parsed: &CliParsed) -> i32 {
    let archive_str = need_pos(parsed, 0, "Usage: betterwinrar --extract-here <archive>");
    let archive = Path::new(archive_str);
    let dest = archive.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."));
    run_extract(archive, &dest, parsed.password.clone(), true, OverwritePolicy::Overwrite)
}

fn cmd_extract(parsed: &CliParsed) -> i32 {
    let archive_str = need_pos(parsed, 0, "Usage: betterwinrar extract <archive> [dest] [--password PW] [--smart]");
    let archive = Path::new(archive_str);
    let dest = parsed
        .pos
        .get(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let policy = if parsed.skip_existing {
        OverwritePolicy::Skip
    } else {
        OverwritePolicy::Overwrite
    };
    run_extract(archive, &dest, parsed.password.clone(), parsed.smart, policy)
}

fn run_extract(archive: &Path, dest: &Path, password: Option<String>, smart: bool, policy: OverwritePolicy) -> i32 {
    let cancel = AtomicBool::new(false);
    let mut prog = cli_progress();
    // low-space pre-check, CLI edition
    if let Ok(entries) = list_entries(archive, password.as_deref()) {
        let needed: u64 = entries.iter().map(|e| e.file_count_size()).sum();
        if needed > 0 {
            if let Some(free) = free_space(dest) {
                if free < needed + needed / 20 {
                    eprintln!(
                        "Not enough free space in {}: need about {}, only {} available. Refusing before touching anything.",
                        dest.display(),
                        format_bytes(needed),
                        format_bytes(free)
                    );
                    return 1;
                }
            }
        }
    }
    let opts = ExtractOptions { password, smart, overwrite: policy, selected: None };
    match extract_archive(archive, dest, &opts, &cancel, &mut prog) {
        Ok(rep) => {
            eprintln!();
            println!(
                "Extracted {} file(s), {} skipped, {} failed to {}",
                rep.extracted,
                rep.skipped,
                rep.failed.len(),
                dest.display()
            );
            for f in &rep.failed {
                eprintln!("  FAILED: {f}");
            }
            if rep.failed.is_empty() { 0 } else { 1 }
        }
        Err(e) => {
            eprintln!("\nError: {e}");
            1
        }
    }
}

fn cmd_test(parsed: &CliParsed) -> i32 {
    let archive = need_pos(parsed, 0, "Usage: betterwinrar test <archive> [--password PW]");
    let cancel = AtomicBool::new(false);
    let mut prog = cli_progress();
    match test_archive(Path::new(archive), parsed.password.as_deref(), &cancel, &mut prog) {
        Ok(rep) => {
            eprintln!();
            if rep.bad.is_empty() {
                println!("OK: {} entries verified", rep.checked);
                0
            } else {
                println!("FAILED: {} bad entries", rep.bad.len());
                for b in &rep.bad {
                    println!("  {b}");
                }
                1
            }
        }
        Err(e) => {
            eprintln!("\nError: {e}");
            1
        }
    }
}

fn cmd_create(parsed: &CliParsed) -> i32 {
    let dest_str = need_pos(parsed, 0, "Usage: betterwinrar create <dest.zip|dest.7z|dest.tar.gz> <inputs...> [--level 0-9] [--password PW]");
    if parsed.pos.len() < 2 {
        eprintln!("create needs at least one input file/folder");
        return 2;
    }
    let dest = Path::new(dest_str);
    let format = dest
        .extension()
        .and_then(|e| e.to_str())
        .and_then(CreateFormat::from_extension)
        .unwrap_or(CreateFormat::Zip);
    let inputs: Vec<PathBuf> = parsed.pos[1..].iter().map(PathBuf::from).collect();
    let opts = CreateOptions {
        format,
        level: parsed.level.unwrap_or(5),
        password: parsed.password.clone(),
        comment: parsed.comment.clone(),
    };
    let cancel = AtomicBool::new(false);
    let mut prog = cli_progress();
    match create_archive(&inputs, dest, &opts, &cancel, &mut prog) {
        Ok(rep) => {
            eprintln!();
            println!(
                "Created {} ({}, {} in -> {} out)",
                dest.display(),
                rep.entries,
                format_bytes(rep.bytes_in),
                format_bytes(rep.bytes_out)
            );
            0
        }
        Err(e) => {
            eprintln!("\nError: {e}");
            1
        }
    }
}

fn cmd_hash(parsed: &CliParsed) -> i32 {
    let file = need_pos(parsed, 0, "Usage: betterwinrar hash <file>");
    match hash_file(Path::new(file)) {
        Ok(h) => {
            println!("SHA-256  {}", h.sha256);
            println!("MD5      {}", h.md5);
            println!("Size     {} ({})", h.size, format_bytes(h.size));
            0
        }
        Err(e) => {
            eprintln!("Error: {e}");
            1
        }
    }
}

fn cmd_split(parsed: &CliParsed) -> i32 {
    let file = need_pos(parsed, 0, "Usage: betterwinrar split <file> <part-size-MB>");
    let mb: u64 = parsed
        .pos
        .get(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(100);
    let cancel = AtomicBool::new(false);
    let mut prog = cli_progress();
    match split_file(Path::new(file), mb * 1024 * 1024, &cancel, &mut prog) {
        Ok(parts) => {
            eprintln!();
            println!("Split into {} part(s):", parts.len());
            for p in &parts {
                println!("  {}", p.display());
            }
            0
        }
        Err(e) => {
            eprintln!("\nError: {e}");
            1
        }
    }
}

fn cmd_join(parsed: &CliParsed) -> i32 {
    let first = need_pos(parsed, 0, "Usage: betterwinrar join <first-part.001> [dest]");
    let first_path = Path::new(first);
    let dest = parsed
        .pos
        .get(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| joined_name(first_path));
    let cancel = AtomicBool::new(false);
    let mut prog = cli_progress();
    match join_parts(first_path, &dest, &cancel, &mut prog) {
        Ok(n) => {
            eprintln!();
            println!("Joined into {} ({})", dest.display(), format_bytes(n));
            0
        }
        Err(e) => {
            eprintln!("\nError: {e}");
            1
        }
    }
}

fn cmd_bench() -> i32 {
    let dir = temp_root().join("betterwinrar-bench");
    let _ = std::fs::remove_dir_all(&dir);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("Error: {e}");
        return 1;
    }
    // 8 MiB of mildly compressible data (text-ish pattern via LCG)
    let mut state: u64 = 0x9E3779B97F4A7C15;
    let mut data = Vec::with_capacity(8 * 1024 * 1024);
    let words = b"betterwinrar benchmark the quick brown fox jumps over the lazy dog 0123456789 ";
    while data.len() < 8 * 1024 * 1024 {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let idx = ((state >> 33) as usize) % words.len();
        data.push(words[idx]);
    }
    let src = dir.join("data.bin");
    if let Err(e) = std::fs::write(&src, &data) {
        eprintln!("Error: {e}");
        return 1;
    }
    let cancel = AtomicBool::new(false);
    let run = |label: &str, format: CreateFormat| {
        let dest = dir.join(format!("bench.{}", format.extension()));
        let mut prog = |_ev: ProgressEvent| {};
        let start = std::time::Instant::now();
        let opts = CreateOptions { format, level: 5, password: None, comment: String::new() };
        match create_archive(&[src.clone()], &dest, &opts, &cancel, &mut prog) {
            Ok(rep) => {
                let secs = start.elapsed().as_secs_f64();
                let mbps = (rep.bytes_in as f64 / 1024.0 / 1024.0) / secs;
                println!(
                    "{label:<14} compress {:>7.1} MB/s   {} -> {}",
                    mbps,
                    format_bytes(rep.bytes_in),
                    format_bytes(rep.bytes_out)
                );
                let outdir = dir.join(format!("bench-out-{}", format.extension()));
                let start2 = std::time::Instant::now();
                let _ = extract_archive(
                    &dest,
                    &outdir,
                    &ExtractOptions::default(),
                    &cancel,
                    &mut prog,
                );
                let secs2 = start2.elapsed().as_secs_f64();
                let mbps2 = (rep.bytes_in as f64 / 1024.0 / 1024.0) / secs2;
                println!("{label:<14} extract   {:>7.1} MB/s", mbps2);
            }
            Err(e) => println!("{label:<14} FAILED: {e}"),
        }
    };
    println!("BetterWinRAR bench — 8 MiB test file\n");
    run("ZIP", CreateFormat::Zip);
    run("7z (LZMA2)", CreateFormat::SevenZ);
    run("TAR.GZ", CreateFormat::TarGz);
    run("TAR.ZST", CreateFormat::TarZst);
    let _ = std::fs::remove_dir_all(&dir);
    0
}
