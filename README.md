# Local PDF to Word

A cross-platform Rust desktop application that converts scanned and digital PDFs into editable Word (`.docx`) documents completely locally using **PDFium**, **PaddleOCR ONNX** models, and **`docx-rs`**, wrapped in a **Tauri v2** shell.

> **Status:** Phase 1 (Workspace, CI/CD, and Dependency Audit) complete. Core conversion modules and full desktop UI are scheduled for Phases 2–3.

---

## Architecture

The project is organized as a Cargo workspace with two crates plus a lightweight Vite + TypeScript frontend:

```text
local-pdf-to-word/
├── Cargo.toml                  # Workspace root + compact dev debuginfo profile
├── .github/
│   ├── workflows/
│   │   ├── ci.yml              # Frontend typecheck/build + cross-OS Rust fmt/clippy/test
│   │   └── release.yml         # Tagged draft release builds via tauri-apps/tauri-action
│   └── dependabot.yml          # Weekly Cargo, npm, and GitHub Actions updates
└── crates/
    ├── core/                   # `pdf2word-core`: PDF rasterization, OCR, layout, DOCX export
    └── app/                    # `pdf2word-app`: Tauri v2 desktop backend + IPC
        └── ui/                 # Vite + TypeScript frontend
```

---

## Verified Dependency Audit (Phase 1)

Exact versions verified in `Cargo.lock` (`rustc 1.100.0`, `cargo 1.100.0` on Windows `x86_64`):

| Role | Crate | Verified Version |
| --- | --- | --- |
| Desktop shell | `tauri` | `2.13.0` |
| Native dialogs | `tauri-plugin-dialog` | `2.9.0` |
| Folder/file opener | `tauri-plugin-opener` | `2.7.3` |
| PDF rasterizer | `pdfium-render` | `0.9.6` |
| PaddleOCR pipeline | `oar-ocr` (`oar-ocr-core`) | `0.11.2` |
| ONNX Runtime bindings | `ort` (`ort-sys`) | `2.0.0-rc.15` |
| DOCX writer | `docx-rs` | `0.4.22` |
| Error handling | `thiserror` | `2.0.21` |
| Async runtime & cancellation | `tokio` / `tokio-util` | `1.54.1` / `0.7.20` |
| Imaging | `image` | `0.25.10` |
| Model download & verification | `reqwest` / `sha2` / `hex` | `0.12.28` / `0.10.9` / `0.4.3` |
| OS app-data directories | `directories` | `6.0.0` |

### Phase 1 Audit Notes

1. **OCR Crate Selection (`oar-ocr` replacing `paddle-ocr-rs`):** During the dependency audit, `paddle-ocr-rs v0.6.1` failed to compile because its `ort = "2.0.0-rc.10"` dependency resolved to `ort v2.0.0-rc.15` (and `ndarray v0.17`), hitting breaking `ort` API changes and expecting embedded ONNX character metadata (`metadata().custom("character")`). Switching to `oar-ocr v0.11.2` resolved cleanly against `ort v2.0.0-rc.15`, compiles cleanly on Windows MSVC, and supports PP-OCRv5/PP-OCRv6 models with external `dict.txt` character dictionaries.
2. **Desktop Artifact Size:** `crates/app/Cargo.toml` uses `crate-type = ["rlib"]` (desktop-only) and the root `Cargo.toml` trims dependency debuginfo in `[profile.dev]` to prevent multi-gigabyte static archive duplication from ONNX Runtime bindings.

---

## System Prerequisites

### 1. PDFium Shared Library (Auto-Downloaded at Runtime)

`pdfium-render` dynamically loads the PDFium shared library at runtime. If PDFium is not already installed locally, the application **automatically downloads and extracts** the matching platform release archive from [bblanchon/pdfium-binaries releases](https://github.com/bblanchon/pdfium-binaries/releases) into the OS local app-data cache (`.../pdfium/`):

| OS / Arch | Archive | Shared Library |
| --- | --- | --- |
| Windows (`x64` / `arm64` / `x86`) | `pdfium-win-x64.tgz` (etc.) | `bin/pdfium.dll` |
| macOS (`Apple Silicon`) | `pdfium-mac-arm64.tgz` | `lib/libpdfium.dylib` |
| macOS (`Intel x64`) | `pdfium-mac-x64.tgz` | `lib/libpdfium.dylib` |
| Linux (`x64` / `arm64` / `musl`) | `pdfium-linux-x64.tgz` (etc.) | `lib/libpdfium.so` |

**Runtime discovery order:**
1. User-configured path saved in app settings (via UI `Locate PDFium` file picker)
2. `PDFIUM_LIB_PATH` environment variable
3. Same directory as the application executable
4. OS app-data directory (`directories::ProjectDirs`, including the auto-downloaded `pdfium/` subfolder)
5. Default OS shared library search path (`PATH`, `LD_LIBRARY_PATH`, `DYLD_LIBRARY_PATH`)

### 2. ONNX Runtime & PaddleOCR PP-OCRv5/v6 Models

- **ONNX Runtime:** Managed via `ort` (`v2.0.0-rc.15` / `ort-sys`), which downloads/links the platform ONNX Runtime binaries during build (`download-binaries`).
- **PaddleOCR Models:** `.onnx` detection/classification/recognition weights and `dict.txt` files are **never committed to Git**. On first run (Phase 2), the model manager downloads and SHA-256-verifies them into the OS local app-data cache:
  - **Windows:** `%LOCALAPPDATA%\local-pdf-to-word\pdf2word\models\`
  - **macOS:** `~/Library/Application Support/com.local-pdf-to-word.pdf2word/models/`
  - **Linux:** `${XDG_DATA_HOME:-~/.local/share}/pdf2word/models/`

### 3. Tauri v2 Platform Toolchain

- **Windows:** Rust toolchain (MSVC), Node.js 22+, and Microsoft Edge WebView2 (preinstalled on Windows 10/11).
- **macOS:** Rust toolchain, Node.js 22+, and Xcode Command Line Tools (`xcode-select --install`).
- **Linux (Ubuntu/Debian):** Rust toolchain, Node.js 22+, and WebKitGTK 4.1 dev packages:
  ```bash
  sudo apt-get update && sudo apt-get install -y \
    libwebkit2gtk-4.1-dev \
    libappindicator3-dev \
    librsvg2-dev \
    patchelf \
    libssl-dev \
    libgtk-3-dev \
    libayatana-appindicator3-dev
  ```

---

## Development, Testing & CI/CD

### Frontend (`crates/app/ui`)

```bash
cd crates/app/ui
npm install
npm run typecheck
npm run build
```

### Rust Workspace

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

### Building Desktop Installers

```bash
# Install UI & Tauri CLI dependencies once
npm --prefix crates/app/ui install

# Build native installers from crates/app (Windows NSIS/MSI, macOS DMG/App, Linux AppImage/DEB)
cd crates/app
./ui/node_modules/.bin/tauri build          # macOS / Linux
.\ui\node_modules\.bin\tauri.cmd build      # Windows (PowerShell)
```

On Windows, installers are output to:
- `target/release/bundle/nsis/Local PDF to Word_0.1.0_x64-setup.exe`
- `target/release/bundle/msi/Local PDF to Word_0.1.0_x64_en-US.msi`

### GitHub Actions Workflows

- **CI (`.github/workflows/ci.yml`):** Runs on pushes and pull requests to `main`. Checks frontend TypeScript/Vite build on Ubuntu, runs `cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` across `ubuntu-latest`, `windows-latest`, and `macos-latest`, then builds the native installers and uploads them as workflow artifacts (`installers-<os>`).
- **Release (`.github/workflows/release.yml`):** Triggered on `v*` tags (or manual dispatch) to build platform installers via `tauri-apps/tauri-action@v0`, attach them to a draft GitHub Release, and upload them as workflow artifacts (`release-installers-<os>`).
- **Dependabot (`.github/dependabot.yml`):** Weekly update checks for Cargo, npm (`crates/app/ui`), and GitHub Actions.
