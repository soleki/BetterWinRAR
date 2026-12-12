//! Explorer right-click menu + file-association registration (HKCU).
//!
//! Implemented by generating a `.reg` file and importing it with
//! `reg.exe`, so installation works from a lone downloaded exe - no
//! PowerShell, no helper script that has to sit next to the executable.
//! Mirrors shell-integration/Install-ExplorerMenu.ps1 exactly (same
//! keys, same verbs) so the script and the in-app installer are
//! interchangeable.

use std::path::Path;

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
    let cmd_compress_zip = format!("\\\"{exe_e}\\\" --compress-zip-here \\\"%1\\\"\"");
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
            for verb in ["BetterWinRAR.ExtractHere", "BetterWinRAR.Open", "BetterWinRAR.ExtractTo"] {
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
    }
}
