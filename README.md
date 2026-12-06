<p align="center">
  <img src="assets/logo.png" alt="PRUNE Logo" width="96" />
</p>

<h1 align="center">PRUNE</h1>

<p align="center">
  <strong>Safe Windows Drive Storage Analyzer &amp; Logged Batch Cleanup Generator</strong><br />
  Built in Rust with <code>eframe</code>/<code>egui</code>, <code>rayon</code>, and Windows APIs.
</p>

---

## Overview

**PRUNE** helps you analyze Windows drives and safely reclaim disk space without risking Windows system files, installed applications, development environments, or personal data.

It follows a strict **two-phase workflow**:

1. **Phase 1 — Read-Only Storage Analysis**
   - Enumerates local fixed drives (`C:\`, `D:\`, `E:\`, etc.) with exact used, free, and total capacities.
   - Scans the selected drive in parallel while skipping Windows directory junctions and reparse points (`FILE_ATTRIBUTE_REPARSE_POINT`) to prevent infinite loops and double-counting.
   - Summarizes top-level folders and categorizes findings into a numbered report:
     - **Safe to Remove (`A1..An`)**: Windows & user temp folders, Prefetch, Windows Update download cache (`SoftwareDistribution\Download`), Delivery Optimization cache, `WER` & `CrashDumps`, GPU shader caches (`D3DSCache`, NVIDIA, AMD, Intel), Explorer `thumbcache_*.db`, browser caches (Chrome, Edge, Brave, Firefox cache folders only), `pip`/`uv`/`npm`/`NuGet` caches, `$Recycle.Bin`, and large `.dmp`/`.tmp`/`.bak`/`.old`/`.log` files.
     - **Move to Another Drive (`M1..Mn`)**: Large personal media (`Videos`, `Music`), game folders on the OS drive (`Riot Games`, `XboxGames`, `Steam`, `Epic Games`, `Medal`), and large standalone archives/ISOs/media—moved safely with `robocopy /MOVE` instead of deleted.
     - **Review Carefully (`R1..Rn`)**: System-managed files (`hiberfil.sys`, `pagefile.sys`, `swapfile.sys`, `WinSxS`, `Windows\Installer`) locked as read-only guidance notes (`DISM` / `powercfg`), plus `Windows.old`, `ProgramData\Package Cache`, `.cargo`/`.gradle` caches, dev build folders (`node_modules`, `target`, `.venv`), and large unclassified directories or files.
   - **Never deletes anything automatically.**

2. **Phase 2 — Interactive Selection, `.bat` Generation & Run Prompt**
   - Approve items individually (`[ ] A1` buttons), via quick buttons (**Select All Safe (A)**, **Select Recommended**, **Clear All**), or by ID range (`e.g. A1-A12, M1`).
   - Validates every selected path against a hardcoded system protection guard (`is_protected_path`) before writing a timestamped `.bat` script and `.log` file to `%USERPROFILE%\Documents\PRUNE\`.
   - Previews the exact generated `.bat` script and prompts you to **Run Cleanup Script Now** (with optional UAC Administrator elevation) or **Do Not Run (Save .bat Only)**, recording `Free BEFORE` and `Free AFTER` in the log.

3. **AutoClean (Embedded `AutoCleaner.bat`)**
   - Available from the dedicated **AutoClean** tab and the **Quick AutoClean** button in the bottom-right of the Scanner dashboard, always prompting **Yes / No** before running.
   - Runs an internally embedded `AutoCleaner.bat` (`include_str!`) targeting **only verified Windows caches and temp files** (`%SystemRoot%\Temp`, `%TEMP%`, `%SystemRoot%\Prefetch`, `SoftwareDistribution\Download`, `INetCache`, GPU shader caches, `CrashDumps`, `WER`, and `thumbcache_*.db`) using junction-safe commands (`/a:d-l`, `/a:-l`) and Rust pre-flight path checks.
   - **Never touches** personal files, `Recent` / Quick Access history, Recycle Bin, browser profiles/passwords, installed applications, or development environments.

---

## Feature Previews

<table>
  <tr>
    <td align="center"><strong>Scanner Dashboard</strong></td>
    <td align="center"><strong>Phase 1 Detection Results</strong></td>
  </tr>
  <tr>
    <td><img src="assets/previews/dashboard.png" alt="PRUNE Scanner Dashboard" width="100%" /></td>
    <td><img src="assets/previews/results.png" alt="PRUNE Detection Results" width="100%" /></td>
  </tr>
  <tr>
    <td align="center"><strong>AutoClean (Caches &amp; Temps Only)</strong></td>
    <td align="center"><strong>Phase 2 .bat Preview &amp; Run Prompt</strong></td>
  </tr>
  <tr>
    <td><img src="assets/previews/autoclean.png" alt="PRUNE AutoClean View" width="100%" /></td>
    <td><img src="assets/previews/phase2_modal.png" alt="PRUNE Phase 2 Run Prompt" width="100%" /></td>
  </tr>
</table>

---

## Project Structure

```text
├── assets/
│   ├── AutoCleaner.bat   # Embedded cache/temp-only AutoClean batch script
│   ├── app.ico           # Multi-resolution Windows PE icon (16..256px)
│   ├── app.rc            # Windows resource & VERSIONINFO manifest
│   ├── icon_64.rgba      # Raw 64x64 RGBA window titlebar icon
│   ├── logo.png          # Project logo
│   └── previews/         # Feature preview screenshots for README
├── src/
│   ├── main.rs           # Entry point, window viewport & icon setup
│   ├── app.rs            # egui UI, filters, selection controls & modals
│   ├── scanner.rs        # Parallel drive scanner & Phase 1 categorizer
│   ├── drives.rs         # Windows drive enumeration & protected-path guard
│   ├── script_gen.rs     # ID parser, Phase 2 .bat generator & Markdown export
│   ├── runner.rs         # Batch runner, UAC elevation & AutoClean validator
│   ├── model.rs          # Core data structures & byte formatting
│   └── theme.rs          # Dark slate UI palette & Windows font loading
├── build.rs              # Compiles assets/app.rc with windres on Windows
└── Cargo.toml
```

---

## Download

Download the standalone `PRUNE.exe` binary (no installer or external DLLs required on Windows 10/11 x64) from the [Latest Release](https://github.com/GhostDog45/PRUNE/releases/latest).

---

## Building from Source (Windows)

### Prerequisites
- [Rust](https://rustup.rs/) (`stable-x86_64-pc-windows-gnu` or `stable-x86_64-pc-windows-msvc`)
- For the GNU toolchain: MSYS2 UCRT64 binutils (`gcc`, `dlltool`, `windres` in `C:\msys64\ucrt64\bin` ahead of any legacy 32-bit MinGW on `PATH`).

### Test & Build

```powershell
# Run unit and end-to-end sandboxed batch tests
cargo test

# Build optimized release binary (target\release\PRUNE.exe)
cargo build --release
```

---

## Safety Guarantees

- **Read-only Phase 1:** Scanning never modifies, moves, or deletes any files.
- **Junction / Reparse Point Protection:** Scanner skips `FILE_ATTRIBUTE_REPARSE_POINT` directories to prevent infinite loops or double-counting; AutoClean uses `dir /b /a:d-l` and `del /f /q /a:-l` so directory junctions are never followed.
- **Protected Path Blocklist:** Core roots (`C:\`, `Windows`, `System32`, `WinSxS`, `Windows\Installer`, `Program Files`, `Users`, `AppData\Local|Roaming`, `Documents`, `Desktop`, `Downloads`, etc.) are blocked from script generation and AutoClean validation.
- **Explicit Approval:** Phase 2 scripts include only user-approved IDs and always prompt before execution.

---

## License

[MIT](LICENSE)
