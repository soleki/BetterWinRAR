//! Explorer right-click menu + file-association registration (HKCU).
//!
//! Implemented by generating a `.reg` file and importing it with
//! `reg.exe`, so installation works from a lone downloaded exe - no
//! PowerShell, no helper script that has to sit next to the executable.
//! Mirrors shell-integration/Install-ExplorerMenu.ps1 exactly (same
//! keys, same verbs) so the script and the in-app installer are
//! interchangeable.

use std::path::{Path, PathBuf};

use crate::archive::{hide_child_console, temp_root};

/// Extensions that get a BetterWinRAR ProgID + shell verbs.
pub const EXTENSIONS: &[&str] = &[
    "zip", "zipx", "jar", "apk", // ZIP family (pure Rust)
    "7z", // 7z (pure Rust)
    "tar", "tgz", "tbz2", "txz", // TAR family (pure Rust)
    "gz", "bz2", "xz", "zst", // single streams (pure Rust)
    "rar", "iso", "cab", "wim", "arj", "lzh", "deb", "rpm", "001", // via 7-Zip engine
];

/// Escape a string for use inside a quoted .reg value.
fn esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn q(s: &str) -> String {
    format!("\"{}\"", esc(s))
}

/// Build the .reg contents that install all ProgIDs, associations and
/// right-click verbs pointing at `exe`.
pub fn build_install_reg(exe: &str) -> String {
    let exe_e = esc(exe);
    // Command values: "\"<exe>\" [flag] \"%1\""
    let cmd_open = format!("\\\"{exe_e}\\\" \\\"%1\\\"\"");
    let cmd_extract_here = format!("\\\"{exe_e}\\\" --extract-here \\\"%1\\\"\"");
    let cmd_extract_to = format!("\\\"{exe_e}\\\" --extract-to-folder \\\"%1\\\"\"");
    let cmd_extract_dialog = format!("\\\"{exe_e}\\\" --extract-dialog \\\"%1\\\"\"");
    let cmd_compress_zip = format!("\\\"{exe_e}\\\" --compress-zip-here \\\"%1\\\"\"");
    let cmd_compress_email = format!("\\\"{exe_e}\\\" --compress-email-here \\\"%1\\\"\"");
    let cmd_compress_zip_email = format!("\\\"{exe_e}\\\" --compress-zip-email-here \\\"%1\\\"\"");
    // Icon shown next to each verb in Explorer's (classic) right-click menu.
    let icon_val = q(&format!("{exe},0"));

    let mut s = String::from("Windows Registry Editor Version 5.00\r\n");
    for ext in EXTENSIONS {
        let prog = format!("BetterWinRAR.{ext}");
        s.push_str(&format!(
            "\r\n[HKEY_CURRENT_USER\\Software\\Classes\\{prog}]\r\n@={}\r\n",
            q(&format!("Archive ({ext}) - BetterWinRAR"))
        ));
        s.push_str(&format!(
            "\r\n[HKEY_CURRENT_USER\\Software\\Classes\\{prog}\\DefaultIcon]\r\n@={}\r\n",
            q(&format!("{exe},0"))
        ));
        s.push_str(&format!(
            "\r\n[HKEY_CURRENT_USER\\Software\\Classes\\{prog}\\shell\\open\\command]\r\n@=\"{cmd_open}\r\n"
        ));
        for (verb_key, label, cmd) in [
            ("BetterWinRAR.ExtractHere", "Extract here (BetterWinRAR)", &cmd_extract_here),
            ("BetterWinRAR.Open", "Open with BetterWinRAR", &cmd_open),
            ("BetterWinRAR.ExtractTo", "Extract to a folder (BetterWinRAR)", &cmd_extract_to),
            ("BetterWinRAR.ExtractFiles", "Extract files... (BetterWinRAR)", &cmd_extract_dialog),
        ] {
            s.push_str(&format!(
                "\r\n[HKEY_CURRENT_USER\\Software\\Classes\\{prog}\\shell\\{verb_key}]\r\n\"MUIVerb\"={}\r\n\"Icon\"={}\r\n",
                q(label),
                icon_val
            ));
            s.push_str(&format!(
                "\r\n[HKEY_CURRENT_USER\\Software\\Classes\\{prog}\\shell\\{verb_key}\\command]\r\n@=\"{cmd}\r\n"
            ));
        }
        // Extension default -> our ProgID, plus per-extension verbs
        // (Explorer merges these even if another app is the default).
        s.push_str(&format!(
            "\r\n[HKEY_CURRENT_USER\\Software\\Classes\\.{ext}]\r\n@={}\r\n",
            q(&prog)
        ));
        for (verb_key, label, cmd) in [
            ("BetterWinRAR.ExtractHere", "Extract here (BetterWinRAR)", &cmd_extract_here),
            ("BetterWinRAR.Open", "Open with BetterWinRAR", &cmd_open),
            ("BetterWinRAR.ExtractTo", "Extract to a folder (BetterWinRAR)", &cmd_extract_to),
            ("BetterWinRAR.ExtractFiles", "Extract files... (BetterWinRAR)", &cmd_extract_dialog),
        ] {
            s.push_str(&format!(
                "\r\n[HKEY_CURRENT_USER\\Software\\Classes\\.{ext}\\shell\\{verb_key}]\r\n\"MUIVerb\"={}\r\n\"Icon\"={}\r\n",
                q(label),
                icon_val
            ));
            s.push_str(&format!(
                "\r\n[HKEY_CURRENT_USER\\Software\\Classes\\.{ext}\\shell\\{verb_key}\\command]\r\n@=\"{cmd}\r\n"
            ));
        }
    }

    // Open-with / Default-apps registration.
    s.push_str(&format!(
        "\r\n[HKEY_CURRENT_USER\\Software\\Classes\\Applications\\betterwinrar.exe]\r\n@={}\r\n",
        q("BetterWinRAR")
    ));
    s.push_str("\r\n[HKEY_CURRENT_USER\\Software\\Classes\\Applications\\betterwinrar.exe\\SupportedTypes]\r\n");
    for ext in EXTENSIONS {
        s.push_str(&format!("{}=\"\"\r\n", q(&format!(".{ext}"))));
    }
    s.push_str(&format!(
        "\r\n[HKEY_CURRENT_USER\\Software\\Classes\\BetterWinRAR\\Capabilities]\r\n\"ApplicationName\"={}\r\n\"ApplicationDescription\"={}\r\n",
        q("BetterWinRAR"),
        q("Fast, free archive manager - extracts ZIP, 7z, TAR, RAR and more")
    ));
    s.push_str("\r\n[HKEY_CURRENT_USER\\Software\\Classes\\BetterWinRAR\\Capabilities\\FileAssociations]\r\n");
    for ext in EXTENSIONS {
        s.push_str(&format!("{}={}\r\n", q(&format!(".{ext}")), q(&format!("BetterWinRAR.{ext}"))));
    }
    s.push_str(&format!(
        "\r\n[HKEY_CURRENT_USER\\Software\\RegisteredApplications]\r\n\"BetterWinRAR\"={}\r\n",
        q("Software\\Classes\\BetterWinRAR\\Capabilities")
    ));

    // Right-click verbs for any file / folder.
    for base in ["*", "Directory"] {
        s.push_str(&format!(
            "\r\n[HKEY_CURRENT_USER\\Software\\Classes\\{base}\\shell\\BetterWinRAR.Compress]\r\n\"MUIVerb\"={}\r\n\"Icon\"={}\r\n",
            q("Add to archive... (BetterWinRAR)"),
            icon_val
        ));
        s.push_str(&format!(
            "\r\n[HKEY_CURRENT_USER\\Software\\Classes\\{base}\\shell\\BetterWinRAR.Compress\\command]\r\n@=\"{cmd_open}\r\n"
        ));
        s.push_str(&format!(
            "\r\n[HKEY_CURRENT_USER\\Software\\Classes\\{base}\\shell\\BetterWinRAR.CompressZip]\r\n\"MUIVerb\"={}\r\n\"Icon\"={}\r\n",
            q("Compress to ZIP (BetterWinRAR)"),
            icon_val
        ));
        s.push_str(&format!(
            "\r\n[HKEY_CURRENT_USER\\Software\\Classes\\{base}\\shell\\BetterWinRAR.CompressZip\\command]\r\n@=\"{cmd_compress_zip}\r\n"
        ));
        s.push_str(&format!(
            "\r\n[HKEY_CURRENT_USER\\Software\\Classes\\{base}\\shell\\BetterWinRAR.CompressEmail]\r\n\"MUIVerb\"={}\r\n\"Icon\"={}\r\n",
            q("Compress and email... (BetterWinRAR)"),
            icon_val
        ));
        s.push_str(&format!(
            "\r\n[HKEY_CURRENT_USER\\Software\\Classes\\{base}\\shell\\BetterWinRAR.CompressEmail\\command]\r\n@=\"{cmd_compress_email}\r\n"
        ));
        s.push_str(&format!(
            "\r\n[HKEY_CURRENT_USER\\Software\\Classes\\{base}\\shell\\BetterWinRAR.CompressZipEmail]\r\n\"MUIVerb\"={}\r\n\"Icon\"={}\r\n",
            q("Compress to ZIP and email (BetterWinRAR)"),
            icon_val
        ));
        s.push_str(&format!(
            "\r\n[HKEY_CURRENT_USER\\Software\\Classes\\{base}\\shell\\BetterWinRAR.CompressZipEmail\\command]\r\n@=\"{cmd_compress_zip_email}\r\n"
        ));
    }
    s
}

/// Build .reg contents removing everything install created.
/// `clear_exts` lists extensions whose `.<ext>` default still points
/// at our ProgID (only those keys are deleted whole, mirroring the
/// uninstall script; other apps' associations are left alone).
pub fn build_remove_reg(clear_exts: &[&str]) -> String {
    let mut s = String::from("Windows Registry Editor Version 5.00\r\n");
    for ext in EXTENSIONS {
        s.push_str(&format!(
            "\r\n[-HKEY_CURRENT_USER\\Software\\Classes\\BetterWinRAR.{ext}]\r\n"
        ));
        if clear_exts.contains(ext) {
            s.push_str(&format!(
                "\r\n[-HKEY_CURRENT_USER\\Software\\Classes\\.{ext}]\r\n"
            ));
        } else {
            for verb in ["BetterWinRAR.ExtractHere", "BetterWinRAR.Open", "BetterWinRAR.ExtractTo", "BetterWinRAR.ExtractFiles"] {
                s.push_str(&format!(
                    "\r\n[-HKEY_CURRENT_USER\\Software\\Classes\\.{ext}\\shell\\{verb}]\r\n"
                ));
            }
        }
    }
    s.push_str("\r\n[-HKEY_CURRENT_USER\\Software\\Classes\\Applications\\betterwinrar.exe]\r\n");
    s.push_str("\r\n[-HKEY_CURRENT_USER\\Software\\Classes\\BetterWinRAR]\r\n");
    s.push_str("\r\n[HKEY_CURRENT_USER\\Software\\RegisteredApplications]\r\n\"BetterWinRAR\"=-\r\n");
    for base in ["*", "Directory"] {
        s.push_str(&format!(
            "\r\n[-HKEY_CURRENT_USER\\Software\\Classes\\{base}\\shell\\BetterWinRAR.Compress]\r\n"
        ));
        s.push_str(&format!(
            "\r\n[-HKEY_CURRENT_USER\\Software\\Classes\\{base}\\shell\\BetterWinRAR.CompressZip]\r\n"
        ));
        s.push_str(&format!(
            "\r\n[-HKEY_CURRENT_USER\\Software\\Classes\\{base}\\shell\\BetterWinRAR.CompressEmail]\r\n"
        ));
        s.push_str(&format!(
            "\r\n[-HKEY_CURRENT_USER\\Software\\Classes\\{base}\\shell\\BetterWinRAR.CompressZipEmail]\r\n"
        ));
    }
    s
}

#[cfg(windows)]
fn run_reg_import(contents: &str) -> Result<(), String> {
    // .reg v5.00 files are UTF-16LE with BOM.
    let path = temp_root().join("betterwinrar-explorer.reg");
    let mut bytes: Vec<u8> = vec![0xFF, 0xFE];
    for u in contents.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    std::fs::write(&path, &bytes).map_err(|e| format!("Cannot write {}: {e}", path.display()))?;
    let mut cmd = std::process::Command::new("reg.exe");
    cmd.args(["import"]).arg(&path);
    hide_child_console(&mut cmd);
    let result = cmd.output();
    let _ = std::fs::remove_file(&path);
    match result {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let detail = if err.is_empty() { stdout } else { err };
            Err(format!("reg import failed (exit {}): {detail}", out.status))
        }
        Err(e) => Err(format!("Cannot run reg.exe: {e}")),
    }
}

#[cfg(windows)]
fn reg_query_default(key: &str) -> Option<String> {
    let mut cmd = std::process::Command::new("reg.exe");
    cmd.args(["query", key, "/ve"]);
    hide_child_console(&mut cmd);
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        if let Some(pos) = line.find("REG_SZ") {
            return Some(line[pos + "REG_SZ".len()..].trim().to_string());
        }
    }
    None
}

/// Install (or update) the Explorer verbs/associations for `exe`.
pub fn install(exe: &Path) -> Result<String, String> {
    #[cfg(windows)]
    {
        let contents = build_install_reg(&exe.to_string_lossy());
        run_reg_import(&contents)?;
        Ok(format!(
            "Explorer right-click menu installed (verbs run {}). Windows 11: look under 'Show more options'.",
            exe.display()
        ))
    }
    #[cfg(not(windows))]
    {
        let _ = exe;
        Err("Explorer integration is Windows-only.".to_string())
    }
}

/// Remove everything install() created.
pub fn remove() -> Result<String, String> {
    #[cfg(windows)]
    {
        let mut clear_exts: Vec<&str> = Vec::new();
        for ext in EXTENSIONS {
            let key = format!("HKCU\\Software\\Classes\\.{ext}");
            if let Some(cur) = reg_query_default(&key) {
                if cur == format!("BetterWinRAR.{ext}") {
                    clear_exts.push(ext);
                }
            }
        }
        let contents = build_remove_reg(&clear_exts);
        run_reg_import(&contents)?;
        Ok("Explorer right-click menu removed.".to_string())
    }
    #[cfg(not(windows))]
    {
        Err("Explorer integration is Windows-only.".to_string())
    }
}

/// The exe path the currently installed verbs point at, if installed.
pub fn installed_exe() -> Option<String> {
    #[cfg(windows)]
    {
        let key = "HKCU\\Software\\Classes\\*\\shell\\BetterWinRAR.CompressZip\\command";
        let raw = reg_query_default(key)?;
        // raw looks like: "\"C:\\path\\betterwinrar.exe\" --compress-zip-here \"%1\""
        let raw = raw.trim();
        if let Some(rest) = raw.strip_prefix('"') {
            if let Some(end) = rest.find('"') {
                return Some(rest[..end].to_string());
            }
        }
        None
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Official 7-Zip download page.
pub const SEVENZIP_DOWNLOAD_PAGE: &str = "https://www.7-zip.org/download.html";

/// Fallback x64 installer URL (7-Zip 26.06, GitHub release asset) used
/// when the download page cannot be fetched or parsed.
const SEVENZIP_FALLBACK_URL: &str =
    "https://github.com/ip7z/7zip/releases/download/26.06/7z2606-x64.exe";

/// Extract the Windows x64 installer URL from the 7-Zip download page
/// HTML. Handles absolute GitHub URLs and relative `a/7zNNNN-x64.exe`
/// links; skips arm64 / msi / extra-archive entries.
pub fn find_x64_installer_url(html: &str) -> Option<String> {
    let mut from = 0usize;
    while let Some(rel) = html[from..].find("-x64.exe") {
        let url_end = from + rel + "-x64.exe".len();
        let start = html[..from + rel]
            .rfind(|c: char| c == '"' || c == '\'' || c == '(' || c.is_whitespace())
            .map(|p| p + 1)
            .unwrap_or(from + rel);
        let cand = &html[start..url_end];
        if let Some(file) = cand.rsplit('/').next() {
            let digits = file
                .strip_prefix("7z")
                .and_then(|rest| rest.split('-').next());
            if let Some(digits) = digits {
                if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
                    if cand.starts_with("http") {
                        return Some(cand.to_string());
                    }
                    if let Some(stripped) = cand.strip_prefix("a/") {
                        return Some(format!("https://www.7-zip.org/a/{stripped}"));
                    }
                    if cand.starts_with('/') {
                        return Some(format!("https://www.7-zip.org{cand}"));
                    }
                }
            }
        }
        from = url_end;
    }
    None
}

/// Resolve the official 7-Zip x64 installer URL. The
/// BETTERWINRAR_7Z_INSTALLER_URL env var overrides it (mirrors/tests).
pub fn sevenzip_installer_url() -> String {
    if let Ok(u) = std::env::var("BETTERWINRAR_7Z_INSTALLER_URL") {
        if u.starts_with("http") {
            return u;
        }
    }
    if let Ok(resp) = ureq::get(SEVENZIP_DOWNLOAD_PAGE)
        .set("User-Agent", "BetterWinRAR")
        .call()
    {
        if let Ok(html) = resp.into_string() {
            if let Some(u) = find_x64_installer_url(&html) {
                return u;
            }
        }
    }
    SEVENZIP_FALLBACK_URL.to_string()
}

/// Download the official 7-Zip x64 installer into the temp folder and
/// return its path. The caller launches it (its own UAC prompt handles
/// elevation).
pub fn download_7zip_installer() -> Result<PathBuf, String> {
    use std::io::{Read as _, Write as _};
    let url = sevenzip_installer_url();
    let dir = temp_root().join("betterwinrar-7zip");
    std::fs::create_dir_all(&dir).map_err(|e| format!("Cannot create {}: {e}", dir.display()))?;
    let dest = dir.join("7z-installer.exe");
    let _ = std::fs::remove_file(&dest);
    let resp = ureq::get(&url)
        .set("User-Agent", "BetterWinRAR")
        .call()
        .map_err(|e| format!("Download failed ({url}): {e}"))?;
    let mut reader = resp.into_reader();
    let mut file = std::fs::File::create(&dest)
        .map_err(|e| format!("Cannot create {}: {e}", dest.display()))?;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("Download failed: {e}"))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])
            .map_err(|e| format!("Cannot write {}: {e}", dest.display()))?;
    }
    file.flush().ok();
    drop(file);
    let len = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
    if len == 0 {
        let _ = std::fs::remove_file(&dest);
        return Err("Downloaded 7-Zip installer is empty.".to_string());
    }
    Ok(dest)
}

fn pe_header_ok(bytes: &[u8]) -> bool {
    if bytes.len() < 0x40 || &bytes[0..2] != b"MZ" {
        return false;
    }
    let pe_off = u32::from_le_bytes([bytes[0x3c], bytes[0x3d], bytes[0x3e], bytes[0x3f]]) as usize;
    bytes.len() >= pe_off + 4 && &bytes[pe_off..pe_off + 4] == b"PE\0\0"
}

/// Launch a downloaded installer after verifying it really is a
/// Windows PE executable. Spawning a non-PE ".exe" from this GUI
/// process can fall back to ShellExecute, which pops a system error
/// dialog and blocks - the header check makes corrupt downloads fail
/// instantly and cleanly instead.
pub fn launch_installer(path: &Path) -> Result<(), String> {
    use std::io::Read as _;
    let mut buf = Vec::new();
    let mut f = std::fs::File::open(path).map_err(|e| format!("Cannot open {}: {e}", path.display()))?;
    f.by_ref()
        .take(64 * 1024)
        .read_to_end(&mut buf)
        .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    if !pe_header_ok(&buf) {
        return Err("downloaded file is not a valid Windows executable".to_string());
    }
    match std::process::Command::new(path).spawn() {
        Ok(_child) => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(windows)]
#[repr(C)]
struct MapiFileDescW {
    ul_reserved: u32,
    flags: u32,
    position: u32,
    path_name: *const u16,
    file_name: *const u16,
    file_type: *const std::ffi::c_void,
}

#[cfg(windows)]
#[repr(C)]
struct MapiMessageW {
    ul_reserved: u32,
    subject: *const u16,
    note_text: *const u16,
    message_type: *const u16,
    date_received: *const u16,
    conversation_id: *const u16,
    flags: u32,
    originator: *const std::ffi::c_void,
    recip_count: u32,
    recips: *const std::ffi::c_void,
    file_count: u32,
    files: *const MapiFileDescW,
}

#[cfg(windows)]
type MapiSendMailFn = unsafe extern "system" fn(
    *mut std::ffi::c_void,
    *const MapiMessageW,
    u32,
    u32,
) -> u32;

/// Open the user's mail composer with `archive` attached, via Simple
/// MAPI (the same mechanism WinRAR's "Compress and email" uses).
/// BETTERWINRAR_EMAIL_DRYRUN=1 skips the compose dialog (tests).
pub fn send_email_with_attachment(archive: &Path, subject: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        if std::env::var_os("BETTERWINRAR_EMAIL_DRYRUN").is_some() {
            return Ok(());
        }
        fn wide(s: &str) -> Vec<u16> {
            s.encode_utf16().chain(std::iter::once(0)).collect()
        }
        let subject_w = wide(subject);
        let path_w = wide(&archive.to_string_lossy());
        let name_w = wide(
            &archive
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "archive.zip".to_string()),
        );
        let file_desc = MapiFileDescW {
            ul_reserved: 0,
            flags: 0,
            position: u32::MAX,
            path_name: path_w.as_ptr(),
            file_name: name_w.as_ptr(),
            file_type: std::ptr::null(),
        };
        let msg = MapiMessageW {
            ul_reserved: 0,
            subject: subject_w.as_ptr(),
            note_text: std::ptr::null(),
            message_type: std::ptr::null(),
            date_received: std::ptr::null(),
            conversation_id: std::ptr::null(),
            flags: 0,
            originator: std::ptr::null(),
            recip_count: 0,
            recips: std::ptr::null(),
            file_count: 1,
            files: &file_desc,
        };
        // Resolve MAPISendMailW at runtime: modern Windows SDKs no
        // longer ship a mapi32 import lib with the symbol.
        use windows_sys::Win32::Foundation::FreeLibrary;
        use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
        let dll_name: Vec<u16> = "mapi32.dll".encode_utf16().chain(std::iter::once(0)).collect();
        let hmod = unsafe { LoadLibraryW(dll_name.as_ptr()) };
        if hmod.is_null() {
            return Err("MAPI32.dll not found (no mail subsystem)".to_string());
        }
        let proc = unsafe { GetProcAddress(hmod, b"MAPISendMailW\0".as_ptr()) };
        let Some(proc) = proc else {
            unsafe { FreeLibrary(hmod) };
            return Err("MAPISendMailW not available in MAPI32.dll".to_string());
        };
        let send: MapiSendMailFn = unsafe { std::mem::transmute(proc) };
        // MAPI_NEW_SESSION (0x2) | MAPI_DIALOG (0x8)
        let rc = unsafe { send(std::ptr::null_mut(), &msg, 0x0000_0002 | 0x0000_0008, 0) };
        unsafe { FreeLibrary(hmod) };
        match rc {
            // 0 = sent/closed normally; 3 = user cancelled the compose
            // window (MAPI_E_USER_ABORT) - not an error for our purposes.
            0 | 3 => Ok(()),
            _ => Err(format!(
                "mail compose failed (MAPI error {rc}); is a mail app configured as default?"
            )),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (archive, subject);
        Err("Email compose is Windows-only.".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_reg_has_verbs_associations_and_escaping() {
        let exe = r"C:\Tools\Better WinRAR\betterwinrar.exe";
        let reg = build_install_reg(exe);
        assert!(reg.starts_with("Windows Registry Editor Version 5.00"));
        // ProgID + open/click verbs
        assert!(reg.contains(r"[HKEY_CURRENT_USER\Software\Classes\BetterWinRAR.zip]"));
        assert!(reg.contains(r#""MUIVerb"="Extract here (BetterWinRAR)""#));
        // Icon next to verbs in Explorer's menu
        assert!(reg.contains(r#""Icon"="C:\\Tools\\Better WinRAR\\betterwinrar.exe,0""#));
        assert!(reg.contains(r#""MUIVerb"="Open with BetterWinRAR""#));
        assert!(reg.contains(r#""MUIVerb"="Extract to a folder (BetterWinRAR)""#));
        assert!(reg.contains(r#""MUIVerb"="Extract files... (BetterWinRAR)""#));
        assert!(reg.contains(r"--extract-dialog"));
        assert!(reg.contains(r#""MUIVerb"="Compress and email... (BetterWinRAR)""#));
        assert!(reg.contains(r"--compress-email-here"));
        assert!(reg.contains(r#""MUIVerb"="Compress to ZIP and email (BetterWinRAR)""#));
        assert!(reg.contains(r"--compress-zip-email-here"));
        // Commands with backslashes doubled and quotes escaped
        assert!(reg.contains(r#"@="\"C:\\Tools\\Better WinRAR\\betterwinrar.exe\" \"%1\"""#));
        assert!(reg.contains(r#"@="\"C:\\Tools\\Better WinRAR\\betterwinrar.exe\" --extract-here \"%1\"""#));
        assert!(reg.contains(r#"@="\"C:\\Tools\\Better WinRAR\\betterwinrar.exe\" --extract-to-folder \"%1\"""#));
        assert!(reg.contains(r#"@="\"C:\\Tools\\Better WinRAR\\betterwinrar.exe\" --compress-zip-here \"%1\"""#));
        // Extension default + capabilities
        assert!(reg.contains("[HKEY_CURRENT_USER\\Software\\Classes\\.zip]\r\n@=\"BetterWinRAR.zip\""));
        assert!(reg.contains(r#""Software\\Classes\\BetterWinRAR\\Capabilities""#));
        assert!(reg.contains(r#"".rar"="BetterWinRAR.rar""#));
        // Any-file verbs, both * and Directory
        assert!(reg.contains(r"[HKEY_CURRENT_USER\Software\Classes\*\shell\BetterWinRAR.CompressZip]"));
        assert!(reg.contains(r#""MUIVerb"="Add to archive... (BetterWinRAR)""#));
        assert!(reg.contains(r"[HKEY_CURRENT_USER\Software\Classes\Directory\shell\BetterWinRAR.Compress]"));
        // Every extension got a ProgID
        for ext in EXTENSIONS {
            assert!(reg.contains(&format!("BetterWinRAR.{ext}")), "missing {ext}");
        }
    }

    #[test]
    fn remove_reg_deletes_only_ours() {
        let reg = build_remove_reg(&["zip"]);
        assert!(reg.contains("[-HKEY_CURRENT_USER\\Software\\Classes\\BetterWinRAR.zip]"));
        assert!(reg.contains("[-HKEY_CURRENT_USER\\Software\\Classes\\.zip]"));
        // .rar default does not point at us -> only its verb subkeys go
        assert!(!reg.contains("[-HKEY_CURRENT_USER\\Software\\Classes\\.rar]\r\n"));
        assert!(reg.contains("[-HKEY_CURRENT_USER\\Software\\Classes\\.rar\\shell\\BetterWinRAR.Open]"));
        assert!(reg.contains("\"BetterWinRAR\"=-"));
        assert!(reg.contains("[-HKEY_CURRENT_USER\\Software\\Classes\\*\\shell\\BetterWinRAR.CompressZip]"));
        assert!(reg.contains("[-HKEY_CURRENT_USER\\Software\\Classes\\Directory\\shell\\BetterWinRAR.Compress]"));
        assert!(reg.contains("[-HKEY_CURRENT_USER\\Software\\Classes\\*\\shell\\BetterWinRAR.CompressEmail]"));
        assert!(reg.contains("[-HKEY_CURRENT_USER\\Software\\Classes\\Directory\\shell\\BetterWinRAR.CompressZipEmail]"));
        assert!(reg.contains("[-HKEY_CURRENT_USER\\Software\\Classes\\.rar\\shell\\BetterWinRAR.ExtractFiles]"));
    }

    #[test]
    fn find_x64_installer_url_picks_x64_exe() {
        let html = r#"<a href="https://github.com/ip7z/7zip/releases/download/26.06/7z2606-arm64.exe">arm</a>
<a href="https://github.com/ip7z/7zip/releases/download/26.06/7z2606-x64.exe">x64</a>"#;
        assert_eq!(
            find_x64_installer_url(html).as_deref(),
            Some("https://github.com/ip7z/7zip/releases/download/26.06/7z2606-x64.exe")
        );
        let html2 = r#"<a href="a/7z2301-x64.msi">msi</a> <a href="a/7z2301-x64.exe">exe</a>"#;
        assert_eq!(
            find_x64_installer_url(html2).as_deref(),
            Some("https://www.7-zip.org/a/7z2301-x64.exe")
        );
        assert_eq!(find_x64_installer_url("<p>nothing here</p>"), None);
    }

    #[test]
    fn pe_header_validation() {
        assert!(!pe_header_ok(b"this is not a real installer"));
        assert!(!pe_header_ok(&[]));
        let mut buf = vec![0u8; 128];
        buf[0] = b'M';
        buf[1] = b'Z';
        buf[0x3c..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        buf[0x40..0x44].copy_from_slice(b"PE\0\0");
        assert!(pe_header_ok(&buf));
        buf[0x40] = b'X';
        assert!(!pe_header_ok(&buf));
    }
}
