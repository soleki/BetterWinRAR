# BetterWinRAR

A faster, free, **no-nag** WinRAR alternative — a single portable `.exe` (~15 MB),
written in Rust with the [egui](https://github.com/emilk/egui) GUI.

No trial countdown, no "please buy a licence" popup on day 41, no ads, no
membership. Ever.

![BetterWinRAR main window](docs/screenshot.png)

## Quick start

```powershell
# Build (needs Rust + MSVC Build Tools on Windows)
cargo build --release
# -> target\release\betterwinrar.exe   (copy it anywhere; it is fully portable)

# Or just run the CLI
.\betterwinrar.exe list archive.zip
.\betterwinrar.exe extract archive.rar C:\out --smart
.\betterwinrar.exe create holiday.zip photos/ --level 9
```

Drop an archive onto the window to extract it. Drop files/folders onto the
window to compress them. Double-click an entry inside an archive to extract
it to a temp folder and open it.

Or grab the latest portable build from
[GitHub Releases](https://github.com/soleki/BetterWinRAR/releases) — no
installer, just the single `.exe`.

### Updates

BetterWinRAR checks GitHub Releases for a newer version automatically on
startup, and on demand via **Help → Check for updates...**. If an update is
available, **Help → About** shows the release notes with a
**Download & install** button: the new exe is downloaded, verified against
its SHA-256 checksum, swapped in place, and the app relaunches. Your
settings file (next to the exe) is untouched.

### Explorer right-click menu + file associations

Easiest: in BetterWinRAR open **Options → Settings...**, scroll to
**Explorer integration**, and click **Install / update Explorer
right-click menu**. It registers the verbs for this exe's current
location, for your Windows account only (no admin) — works from a
lone downloaded exe, no scripts needed. If you move the exe later,
click Install again so the verbs follow it; **Remove Explorer menu**
in the same place undoes everything.

Scripting / command line instead:

```
betterwinrar --install-explorer-menu     # or --remove-explorer-menu
# or double-click shell-integration\Install-ExplorerMenu.bat
```

Adds *Open with / Extract here / Extract to a folder / Extract
files... (BetterWinRAR)* on archives and *Add to archive... / Compress
to ZIP / Compress and email... / Compress to ZIP and email
(BetterWinRAR)* on any file/folder (the email verbs compress first,
then open your mail composer with the archive attached). Labels are
fixed text — WinRAR's per-selection names (`Add to "x.rar"`) need a
shell-extension DLL (see Roadmap). On Windows 11 the classic verbs
live under **Show more options** (the modern menu needs an
MSIX-packaged COM extension).

## Tauri + Rust, or egui? — the verdict

**egui, for this app.** The full reasoning:

| | egui (chosen) | Tauri + web frontend |
|---|---|---|
| Binary | One native `.exe`, ~9 MB, nothing to install | Smaller shell, but needs the **WebView2** runtime on Windows 10 machines that lack it |
| Startup | Window with final UI in ~200–300 ms | + webview spin-up, blank-then-render flash |
| 10k-entry archive lists | Virtualised table drawn directly in Rust; zero per-row overhead | Every row crosses JS↔Rust IPC — pagination/streaming needed or the UI stutters |
| Background jobs | Worker threads stream progress over a channel, same language end-to-end | Rust-side async + IPC events; easy to accidentally block the UI thread |
| Look & feel | Custom-drawn widgets — needs theming effort to look native | HTML/CSS looks polished almost for free (drag-drop, animations, Win11 styling) |
| Tooling | One language (Rust), one binary, `cargo build` and done | Rust + HTML/JS + Node tooling, two ecosystems to keep in sync |
| Consistency | Identical pixels/behaviour on every OS | WebKitGTK (Linux) / WKWebView (macOS) / WebView2 (Windows) quirks |

Tauri is the better pick when the UI *is* a web app (rich text editing,
embedded web content, a frontend team). An archive manager is a **data
table + background file IO** app — exactly egui's home turf. The UI here is
still fully themed (dark/light, accent colour, resizable columns).

## Formats

| Format | Open / list | Extract | Create | Password |
|---|:---:|:---:|:---:|:---:|
| ZIP / ZIPX / JAR / APK … | ✅ | ✅ | ✅ | ✅ AES-256 (+ ZipCrypto read) |
| 7z (LZMA2, COPY, BZip2, PPMd, Deflate, + Zstd/Brotli/LZ4 codecs) | ✅ | ✅ | ✅ LZMA2/COPY | ✅ AES-256, encrypted headers |
| TAR, TAR.GZ, TAR.BZ2, TAR.XZ, TAR.ZST | ✅ | ✅ | ✅ | — (TAR has no encryption) |
| GZ / BZ2 / XZ / ZST (single stream) | ✅ | ✅ | via TAR.* | — |
| **RAR4/RAR5, ISO, CAB, WIM, ARJ, LZH, DEB, RPM, ACE…** | ✅ via 7-Zip engine | ✅ | ❌¹ | read ✅ |
| Multi-volume sets (`.part01.rar`, `.r00`, `.7z.001`, `.zip.001`) | ✅ via 7-Zip engine | ✅ | split any file into `.001` parts² | — |
| SFX `.exe` with a 7z payload | ✅ (signature scan) | ✅ via 7-Zip engine | ❌ | read ✅ |

¹ RAR *creation* is proprietary (UnRAR is extraction-only under its licence),
so like PeaZip/7-Zip we create ZIP and 7z instead. RAR extraction uses the
official 7-Zip engine when found: next to `betterwinrar.exe`, on your
`PATH`, in `%ProgramFiles%\7-Zip`, or via the `BETTERWINRAR_7Z` env var.
ZIP/7z/TAR are pure Rust and need **zero** external tools. If 7-Zip isn't
installed yet, BetterWinRAR offers on first run to download and install
it for you (or anytime via **Options → Install 7-Zip engine...**).

² Generic split/join: split produces `file.zip.001`, `.002`, …; join checks
the sequence and **names the exact missing volume** instead of failing
halfway with a generic error.

## Features (best-of the existing tools)

Borrowed deliberately from the strongest open-source archivers:

- **From WinRAR** — the classic layout (menu bar, big icon toolbar with
  Add/Extract To/Test/View/Delete/Find/Wizard/Info/Comment, address bar,
  archive tab, Name/Size/Packed/Ratio/Modified columns, status bar with
  free-disk space), volumes/split, AES passwords, archive comments
  (view/edit ZIP comments), Delete selected entries (archive rewrite),
  extract-here/to/smart, test integrity, add-to-archive (ZIP append).
  Themes (Options → Settings): **Midnight** true-black (default),
  WinRAR Classic silver, Dark Graphite, and Light. Settings also has the
  temporary-files folder (where preview/temp extractions live), the
  auto-expand-on-open toggle, the hover-preview on/off tick-box, and
  “set as Windows default” + Explorer-menu installation.
- **From 7-Zip / NanaZip** — battle-tested format/codec coverage including
  the 7-Zip-ZS extra codecs (Zstd, Brotli, LZ4, PPMd), modern dark UI,
  smart extraction that unwraps a lone top-level folder.
- **From PeaZip** — instant entry filter, format conversion, split/join,
  file hashing (SHA-256/MD5), portable settings file next to the exe,
  CLI parity for everything the GUI does.
- **From Ziplark** — missing-volume naming, verify-without-writing
  (`Test` decompresses to a sink), per-entry failure collection so a
  damaged archive yields *what's readable* plus a list of what failed,
  encrypted-header archives prompt for a password instead of dying,
  SFX payload detection.
- **From HatchZip** — **low-disk-space pre-check**: before extracting we
  compare the uncompressed total against free space and refuse *before
  touching anything*, instead of dying at file 6 of 21 with a nearly-full
  disk (and a half-extracted mess).

Plus: a **directory tree view** inside archives — folders expand/collapse
in place (click a folder or its chevron) with connector lines, folder
icons, and aggregated sizes, plus Expand all / Collapse all buttons.
Typing in the filter switches back to a flat match list.
Plus: **hover previews** — rest the mouse on an image entry (PNG/JPG/GIF/
BMP/WebP/TIFF/ICO) and a floating preview appears by the cursor, with
animated GIF playback. The image is temp-extracted to a preview cache in
%TEMP% and **deleted when the archive is closed** (or the app exits);
decoding failures show "No preview available" instead of errors.
Plus: zip-slip protection on every entry path, background jobs with
progress/speed/ETA and Cancel (Esc), Ctrl+O / Ctrl+E / Ctrl+A / F5
shortcuts, recent archives, double-click-to-preview entries, dark/light
themes, and a full CLI (`list`, `extract`, `create`, `test`, `hash`,
`split`, `join`, `bench`, `--extract-here`).

### Benchmark (this machine, 8 MiB test file, `betterwinrar bench`)

```
ZIP            compress    52.5 MB/s   8.00 MB -> 5.00 MB
ZIP            extract     195.8 MB/s
7z (LZMA2)     compress      1.6 MB/s   8.00 MB -> 4.89 MB     <- pure-Rust LZMA encoder is slow (see Roadmap)
7z (LZMA2)     extract      27.3 MB/s
TAR.GZ         compress    55.4 MB/s
TAR.ZST        compress    63.0 MB/s   extract 261.3 MB/s
```

### Honest limitations (v1.1)

- Media previews work without FFmpeg via Windows Media Foundation codecs.
  HEVC/AV1/VP9 may need Microsoft's codec extensions installed; exotic
  containers (MKV/FLV) fall back to your default player. Seeking inside a
  long file without FFmpeg is decode-and-drop, so it can be slow.

- 7z *creation* uses the pure-Rust LZMA2 encoder: best-in-class sizes,
  worst-in-class speed at Normal/Maximum. For speed use ZIP (Fast) or
  TAR.ZST; for tiny archives use 7z Maximum. Delegating creation to a
  bundled/found 7-Zip engine (like PeaZip does) is the top roadmap item.
- TAR entries that are symlinks/hardlinks are refused on extraction for
  safety, and a corrupt entry *header* ends a TAR scan (later entries may
  still be readable after resync — recovery scanning is roadmap work).
- ZIPX entries using PPMd are listed but extraction falls back to the
  7-Zip engine error path where present.
- Windows 11's *modern* (compact) right-click menu needs MSIX packaging;
  we register the classic verbs ("Show more options").

## Security notes

- Entry paths are sanitised (`../`, absolute paths and drive prefixes are
  rejected) — no zip-slip writes outside the destination.
- Passwords live in memory for the session only. They are **never** written
  to the settings file or anywhere else.
- Create passwords use AES-256 (ZIP AE-2 style via the `zip` crate; 7z
  AES-256-CBC with header encryption).

## Project layout

```
src/main.rs     CLI + GUI entry point (--extract-here powers the Explorer menu)
src/app.rs      egui UI: table, dialogs, background-job plumbing, settings
src/theme.rs    centralised palettes (Midnight/Dark/Light/WinRAR) + spacing scale
src/archive.rs  engine: pure-Rust ZIP/7z/TAR + 7-Zip-engine fallback, tests
build.rs        embeds assets/betterwinrar.ico on Windows
shell-integration/  Install/Uninstall Explorer menu (.ps1, HKCU, no admin)
```

## Roadmap

- [ ] Delegate 7z creation to a found/bundled 7-Zip engine (solid blocks,
      20× faster LZMA) with pure-Rust fallback; bundle `7z.exe` in releases
      so RAR works out-of-the-box with zero setup.
- [ ] TAR recovery-mode scanning + WinRAR-style `repair` for damaged ZIPs.
- [ ] Delete/rename entries in place (rewrite ZIP/7z without re-extracting).
- [ ] Self-extracting (.exe) archive *creation* for ZIP/7z.
- [ ] MSIX package with the modern Windows 11 context-menu extension.
- [ ] Solid-archive toggle for 7z creation; store-mode "benchmark" presets
      tuned per format; parallel extraction of non-solid entries.
- [ ] Translations (the UI strings are centralised enough to extract).

## Credits & trademark note

BetterWinRAR is an independent project, not affiliated with RARLAB or
WinRAR. "WinRAR"/"RAR" are trademarks of their respective owners; RAR
extraction is provided via the free 7-Zip engine under its own licence.
Features were inspired by WinRAR, 7-Zip, NanaZip, PeaZip, Ziplark and
HatchZip — all of which are excellent; this one aims to be the fast,
portable, zero-nag single-file option.

Licence: MIT (see `LICENSE`). Third-party crates keep their own licences
(`cargo about` for the full list); the optional 7-Zip engine is a separate
program invoked at runtime, not linked code.
