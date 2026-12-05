import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { open } from "@tauri-apps/plugin-dialog";

type OcrLanguage = "english" | "chinese_english" | "latin" | "japanese" | "korean";

interface PdfiumStatus {
  available: boolean;
  resolvedPath: string | null;
  searchedPaths: string[];
}

interface ModelCacheStatus {
  language: OcrLanguage;
  modelsDir: string;
  ready: boolean;
  missingFiles: string[];
}

interface EnvironmentStatus {
  pdfium: PdfiumStatus;
  models: ModelCacheStatus;
  defaultOutputDir: string;
}

interface PdfiumDownloadProgressEvent {
  assetName: string;
  libraryFilename: string;
  stage: "downloading" | "extracting";
  bytesDownloaded: number;
  totalBytes: number | null;
}

interface ModelDownloadProgressEvent {
  language: OcrLanguage;
  fileName: string;
  fileIndex: number;
  totalFiles: number;
  bytesDownloaded: number;
  totalBytes: number | null;
}

interface ConversionProgressEvent {
  fileIndex: number;
  totalFiles: number;
  filePath: string;
  status: string;
  pageNumber: number;
  pagesProcessed: number;
  totalPages: number;
}

interface PagePreviewEvent {
  filePath: string;
  pageNumber: number;
  totalPages: number;
  previewPngBase64: string | null;
  plainText: string;
}

interface LogEvent {
  level: string;
  message: string;
}

interface ConversionCompleteEvent {
  totalFiles: number;
  succeededFiles: number;
  cancelled: boolean;
  outputDir: string;
  outputFiles: string[];
}

interface ConversionErrorEvent {
  filePath: string | null;
  message: string;
}

interface QueueItem {
  path: string;
  status: string;
}

const state = {
  queue: [] as QueueItem[],
  busy: false,
  lastOutputDir: "",
  env: null as EnvironmentStatus | null,
  pdfiumAutoAttempted: false,
  previews: [] as PagePreviewEvent[],
  previewIndex: -1,
};

function byId<T extends HTMLElement>(id: string): T {
  const el = document.getElementById(id);
  if (!el) {
    throw new Error(`Missing expected UI element #${id}`);
  }
  return el as T;
}

const pdfiumBadge = byId<HTMLSpanElement>("pdfium-badge");
const pdfiumDetail = byId<HTMLSpanElement>("pdfium-detail");
const modelBadge = byId<HTMLSpanElement>("model-badge");
const modelDetail = byId<HTMLSpanElement>("model-detail");
const downloadPdfiumBtn = byId<HTMLButtonElement>("download-pdfium-btn");
const locatePdfiumBtn = byId<HTMLButtonElement>("locate-pdfium-btn");
const downloadModelsBtn = byId<HTMLButtonElement>("download-models-btn");
const refreshEnvBtn = byId<HTMLButtonElement>("refresh-env-btn");
const openOutputBtn = byId<HTMLButtonElement>("open-output-btn");
const downloadProgressWrap = byId<HTMLDivElement>("download-progress-wrap");
const downloadProgressText = byId<HTMLSpanElement>("download-progress-text");
const downloadProgressPct = byId<HTMLSpanElement>("download-progress-pct");
const downloadProgressBar = byId<HTMLDivElement>("download-progress-bar");
const toastBanner = byId<HTMLDivElement>("toast-banner");

const dropzone = byId<HTMLDivElement>("dropzone");
const addFilesBtn = byId<HTMLButtonElement>("add-files-btn");
const clearQueueBtn = byId<HTMLButtonElement>("clear-queue-btn");
const queueList = byId<HTMLUListElement>("queue-list");

const languageSelect = byId<HTMLSelectElement>("language-select");
const dpiSelect = byId<HTMLSelectElement>("dpi-select");
const pageRangeInput = byId<HTMLInputElement>("page-range-input");
const outputDirInput = byId<HTMLInputElement>("output-dir-input");
const chooseOutputBtn = byId<HTMLButtonElement>("choose-output-btn");
const startBtn = byId<HTMLButtonElement>("start-btn");
const cancelBtn = byId<HTMLButtonElement>("cancel-btn");

const progressSummary = byId<HTMLSpanElement>("progress-summary");
const conversionProgressBar = byId<HTMLDivElement>("conversion-progress-bar");
const logConsole = byId<HTMLPreElement>("log-console");

const prevPageBtn = byId<HTMLButtonElement>("prev-page-btn");
const nextPageBtn = byId<HTMLButtonElement>("next-page-btn");
const previewPageSelect = byId<HTMLSelectElement>("preview-page-select");
const previewImageWrap = byId<HTMLDivElement>("preview-image-wrap");
const previewText = byId<HTMLPreElement>("preview-text");

function fileBasename(fullPath: string): string {
  const parts = fullPath.split(/[/\\]/);
  return parts[parts.length - 1] || fullPath;
}

function formatMegabytes(bytes: number): string {
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function showToast(message: string, kind: "error" | "info" = "error"): void {
  toastBanner.textContent = message;
  toastBanner.className = kind === "info" ? "toast info" : "toast";
}

function clearToast(): void {
  toastBanner.className = "toast hidden";
  toastBanner.textContent = "";
}

function appendLog(level: string, message: string): void {
  const stamp = new Date().toLocaleTimeString();
  const line = `[${stamp}] [${level.toUpperCase()}] ${message}`;
  logConsole.textContent =
    logConsole.textContent === "Ready." ? line : `${logConsole.textContent}\n${line}`;
  logConsole.scrollTop = logConsole.scrollHeight;
}

function syncButtons(): void {
  const readyToConvert =
    !state.busy &&
    state.queue.length > 0 &&
    Boolean(state.env?.pdfium.available) &&
    Boolean(state.env?.models.ready);

  startBtn.disabled = !readyToConvert;
  cancelBtn.disabled = !state.busy;
  addFilesBtn.disabled = state.busy;
  clearQueueBtn.disabled = state.busy || state.queue.length === 0;
  downloadPdfiumBtn.disabled = state.busy || Boolean(state.env?.pdfium.available);
  downloadModelsBtn.disabled = state.busy || Boolean(state.env?.models.ready);
  locatePdfiumBtn.disabled = state.busy;
  refreshEnvBtn.disabled = state.busy;
  languageSelect.disabled = state.busy;

  const outPath = outputDirInput.value.trim() || state.lastOutputDir;
  openOutputBtn.disabled = outPath.length === 0;
}

function renderQueue(): void {
  queueList.innerHTML = "";
  if (state.queue.length === 0) {
    const empty = document.createElement("li");
    empty.className = "queue-empty";
    empty.textContent = "No PDFs queued yet.";
    queueList.appendChild(empty);
    syncButtons();
    return;
  }

  for (const item of state.queue) {
    const li = document.createElement("li");
    li.className = "queue-row";

    const name = document.createElement("span");
    name.className = "queue-name";
    name.title = item.path;
    name.textContent = fileBasename(item.path);

    const right = document.createElement("div");
    right.className = "queue-right";

    const badge = document.createElement("span");
    badge.className =
      item.status === "Done"
        ? "badge badge-ok"
        : item.status.startsWith("Error")
          ? "badge badge-err"
          : "badge badge-warn";
    badge.textContent = item.status;

    const removeBtn = document.createElement("button");
    removeBtn.type = "button";
    removeBtn.className = "btn btn-small btn-secondary";
    removeBtn.textContent = "Remove";
    removeBtn.disabled = state.busy;
    removeBtn.addEventListener("click", () => {
      state.queue = state.queue.filter((q) => q.path !== item.path);
      renderQueue();
    });

    right.appendChild(badge);
    right.appendChild(removeBtn);
    li.appendChild(name);
    li.appendChild(right);
    queueList.appendChild(li);
  }

  syncButtons();
}

function addFilesToQueue(paths: string[]): void {
  let added = 0;
  for (const p of paths) {
    if (!p.toLowerCase().endsWith(".pdf")) {
      continue;
    }
    if (!state.queue.some((q) => q.path === p)) {
      state.queue.push({ path: p, status: "Queued" });
      added += 1;
    }
  }
  if (added > 0) {
    clearToast();
    renderQueue();
  }
}

function renderPreviewAt(index: number): void {
  if (index < 0 || index >= state.previews.length) {
    prevPageBtn.disabled = true;
    nextPageBtn.disabled = true;
    previewPageSelect.disabled = true;
    return;
  }

  state.previewIndex = index;
  const item = state.previews[index];

  previewPageSelect.innerHTML = "";
  state.previews.forEach((p, idx) => {
    const opt = document.createElement("option");
    opt.value = String(idx);
    opt.textContent = `${fileBasename(p.filePath)} — Page ${p.pageNumber}/${p.totalPages}`;
    previewPageSelect.appendChild(opt);
  });
  previewPageSelect.value = String(index);
  previewPageSelect.disabled = false;
  prevPageBtn.disabled = index === 0;
  nextPageBtn.disabled = index >= state.previews.length - 1;

  if (item.previewPngBase64) {
    const img = document.createElement("img");
    img.src = `data:image/png;base64,${item.previewPngBase64}`;
    img.alt = `Page ${item.pageNumber} preview`;
    previewImageWrap.innerHTML = "";
    previewImageWrap.appendChild(img);
  } else {
    previewImageWrap.innerHTML = '<p class="muted">No image preview available.</p>';
  }

  previewText.textContent =
    item.plainText.trim().length > 0 ? item.plainText : "(No text detected on this page.)";
}

function applyEnvironment(env: EnvironmentStatus): void {
  state.env = env;

  if (env.pdfium.available) {
    pdfiumBadge.className = "badge badge-ok";
    pdfiumBadge.textContent = "PDFium Ready";
    pdfiumDetail.textContent = env.pdfium.resolvedPath ?? "System shared library";
  } else {
    pdfiumBadge.className = "badge badge-err";
    pdfiumBadge.textContent = "PDFium Missing";
    pdfiumDetail.textContent =
      "Not found locally. Click 'Download PDFium' to fetch from bblanchon/pdfium-binaries or 'Locate PDFium'.";
  }

  if (env.models.ready) {
    modelBadge.className = "badge badge-ok";
    modelBadge.textContent = "Models Cached";
    modelDetail.textContent = env.models.modelsDir;
  } else {
    modelBadge.className = "badge badge-warn";
    modelBadge.textContent = `Models Missing (${env.models.missingFiles.length})`;
    modelDetail.textContent = `Missing: ${env.models.missingFiles.join(", ")}`;
  }

  if (!outputDirInput.value.trim()) {
    outputDirInput.value = env.defaultOutputDir;
  }

  syncButtons();
}

async function refreshEnvironment(): Promise<void> {
  try {
    const language = languageSelect.value as OcrLanguage;
    const env = await invoke<EnvironmentStatus>("check_environment", { language });
    applyEnvironment(env);
  } catch (err) {
    showToast(`Setup check failed: ${String(err)}`);
  }
}

async function downloadPdfium(autoTriggered: boolean): Promise<void> {
  if (state.busy || state.env?.pdfium.available) {
    return;
  }

  clearToast();
  state.busy = true;
  syncButtons();
  pdfiumBadge.className = "badge badge-warn";
  pdfiumBadge.textContent = "Downloading PDFium...";
  pdfiumDetail.textContent = "Fetching latest release from bblanchon/pdfium-binaries...";
  downloadProgressWrap.classList.remove("hidden");
  downloadProgressText.textContent = "Downloading PDFium...";
  downloadProgressBar.style.width = "0%";
  downloadProgressPct.textContent = "0%";

  try {
    const pdfium = await invoke<PdfiumStatus>("download_pdfium");
    if (state.env) {
      applyEnvironment({ ...state.env, pdfium });
    } else {
      await refreshEnvironment();
    }
    showToast("PDFium downloaded from bblanchon/pdfium-binaries and ready.", "info");
  } catch (err) {
    if (state.env) {
      applyEnvironment(state.env);
    }
    const prefix = autoTriggered ? "Automatic PDFium download failed" : "PDFium download failed";
    showToast(
      `${prefix}: ${String(err)}. Click 'Download PDFium' to retry or 'Locate PDFium' to pick a local binary.`
    );
  } finally {
    state.busy = false;
    downloadProgressWrap.classList.add("hidden");
    syncButtons();
  }
}

async function setupListeners(): Promise<void> {
  await listen<PdfiumDownloadProgressEvent>("pdfium-download-progress", (event) => {
    const p = event.payload;
    downloadProgressWrap.classList.remove("hidden");
    if (p.stage === "extracting") {
      downloadProgressText.textContent = `Extracting ${p.libraryFilename} from ${p.assetName}...`;
      downloadProgressPct.textContent = "100%";
      downloadProgressBar.style.width = "100%";
    } else if (p.totalBytes && p.totalBytes > 0) {
      const pct = Math.min(100, Math.round((p.bytesDownloaded / p.totalBytes) * 100));
      downloadProgressText.textContent = `Downloading ${p.assetName} (${formatMegabytes(p.bytesDownloaded)} / ${formatMegabytes(p.totalBytes)})`;
      downloadProgressPct.textContent = `${pct}%`;
      downloadProgressBar.style.width = `${pct}%`;
    } else {
      downloadProgressText.textContent = `Downloading ${p.assetName} (${formatMegabytes(p.bytesDownloaded)})`;
      downloadProgressPct.textContent = "...";
      downloadProgressBar.style.width = "35%";
    }
  });

  await listen<ModelDownloadProgressEvent>("model-download-progress", (event) => {
    const p = event.payload;
    downloadProgressWrap.classList.remove("hidden");
    const pct =
      p.totalBytes && p.totalBytes > 0
        ? Math.min(100, Math.round((p.bytesDownloaded / p.totalBytes) * 100))
        : 0;
    downloadProgressText.textContent = `Downloading ${p.fileName} (${p.fileIndex}/${p.totalFiles})`;
    downloadProgressPct.textContent = `${pct}%`;
    downloadProgressBar.style.width = `${pct}%`;
  });

  await listen<ConversionProgressEvent>("conversion-progress", (event) => {
    const p = event.payload;
    const item = state.queue.find((q) => q.path === p.filePath);
    if (item) {
      if (p.status === "done") {
        item.status = "Done";
      } else if (p.status === "cancelled") {
        item.status = "Cancelled";
      } else if (p.status === "error") {
        item.status = "Error";
      } else if (p.totalPages > 0) {
        item.status = `Page ${p.pagesProcessed}/${p.totalPages}`;
      } else {
        item.status = "Starting...";
      }
      renderQueue();
    }

    const totalPages = Math.max(1, p.totalPages);
    const fileRatio = (p.fileIndex - 1 + p.pagesProcessed / totalPages) / Math.max(1, p.totalFiles);
    const pct = Math.min(100, Math.round(fileRatio * 100));
    conversionProgressBar.style.width = `${pct}%`;
    progressSummary.textContent = `File ${p.fileIndex}/${p.totalFiles} — Page ${p.pagesProcessed}/${p.totalPages}`;
  });

  await listen<PagePreviewEvent>("conversion-page-preview", (event) => {
    state.previews.push(event.payload);
    renderPreviewAt(state.previews.length - 1);
  });

  await listen<LogEvent>("conversion-log", (event) => {
    appendLog(event.payload.level, event.payload.message);
  });

  await listen<ConversionErrorEvent>("conversion-error", (event) => {
    showToast(event.payload.message);
    appendLog("error", event.payload.message);
  });

  await listen<ConversionCompleteEvent>("conversion-complete", (event) => {
    const res = event.payload;
    state.busy = false;
    state.lastOutputDir = res.outputDir;
    downloadProgressWrap.classList.add("hidden");

    if (res.cancelled) {
      progressSummary.textContent = "Cancelled";
      showToast("Conversion cancelled.", "error");
    } else {
      conversionProgressBar.style.width = "100%";
      progressSummary.textContent = `Finished ${res.succeededFiles}/${res.totalFiles} file(s)`;
      showToast(
        `Converted ${res.succeededFiles} of ${res.totalFiles} PDF file(s) to DOCX.`,
        "info"
      );
    }

    if (!state.env?.pdfium.available) {
      void refreshEnvironment();
    }
    renderQueue();
  });

  const webview = getCurrentWebview();
  await webview.onDragDropEvent((event) => {
    if (event.payload.type === "enter" || event.payload.type === "over") {
      dropzone.classList.add("drag-active");
    } else if (event.payload.type === "drop") {
      dropzone.classList.remove("drag-active");
      if (!state.busy) {
        addFilesToQueue(event.payload.paths);
      }
    } else {
      dropzone.classList.remove("drag-active");
    }
  });
}

function wireControls(): void {
  refreshEnvBtn.addEventListener("click", () => {
    void refreshEnvironment();
  });

  languageSelect.addEventListener("change", () => {
    void refreshEnvironment();
  });

  downloadPdfiumBtn.addEventListener("click", () => {
    void downloadPdfium(false);
  });

  locatePdfiumBtn.addEventListener("click", async () => {
    const selected = await open({
      title: "Select PDFium Shared Library (pdfium.dll / libpdfium)",
      multiple: false,
    });
    if (typeof selected === "string" && selected.length > 0) {
      try {
        const env = await invoke<EnvironmentStatus>("set_pdfium_path", {
          path: selected,
          language: languageSelect.value as OcrLanguage,
        });
        applyEnvironment(env);
        clearToast();
      } catch (err) {
        showToast(String(err));
      }
    }
  });

  downloadModelsBtn.addEventListener("click", async () => {
    clearToast();
    state.busy = true;
    syncButtons();
    downloadProgressWrap.classList.remove("hidden");
    downloadProgressBar.style.width = "0%";
    downloadProgressPct.textContent = "0%";

    try {
      const models = await invoke<ModelCacheStatus>("download_models", {
        language: languageSelect.value as OcrLanguage,
      });
      if (state.env) {
        applyEnvironment({ ...state.env, models });
      } else {
        await refreshEnvironment();
      }
      showToast("PaddleOCR models downloaded and SHA-256 verified.", "info");
    } catch (err) {
      showToast(`Model download failed: ${String(err)}`);
    } finally {
      state.busy = false;
      downloadProgressWrap.classList.add("hidden");
      syncButtons();
    }
  });

  addFilesBtn.addEventListener("click", async () => {
    const selected = await open({
      title: "Select PDF Documents",
      multiple: true,
      filters: [{ name: "PDF Documents", extensions: ["pdf"] }],
    });
    if (Array.isArray(selected)) {
      addFilesToQueue(selected);
    } else if (typeof selected === "string") {
      addFilesToQueue([selected]);
    }
  });

  clearQueueBtn.addEventListener("click", () => {
    state.queue = [];
    renderQueue();
  });

  chooseOutputBtn.addEventListener("click", async () => {
    const selected = await open({
      title: "Select Output Directory",
      directory: true,
      multiple: false,
    });
    if (typeof selected === "string" && selected.length > 0) {
      outputDirInput.value = selected;
      syncButtons();
    }
  });

  startBtn.addEventListener("click", async () => {
    clearToast();
    state.previews = [];
    state.previewIndex = -1;
    previewPageSelect.innerHTML = "";
    previewImageWrap.innerHTML = '<p class="muted">Rendering first page...</p>';
    previewText.textContent = "Running OCR...";
    conversionProgressBar.style.width = "0%";

    for (const item of state.queue) {
      item.status = "Queued";
    }
    state.busy = true;
    renderQueue();

    const pageRange = pageRangeInput.value.trim();
    const outDir = outputDirInput.value.trim();

    try {
      await invoke("start_conversion", {
        request: {
          files: state.queue.map((q) => q.path),
          outputDir: outDir.length > 0 ? outDir : null,
          language: languageSelect.value as OcrLanguage,
          dpi: Number(dpiSelect.value),
          pageRange: pageRange.length > 0 ? pageRange : null,
        },
      });
    } catch (err) {
      state.busy = false;
      showToast(String(err));
      renderQueue();
    }
  });

  cancelBtn.addEventListener("click", async () => {
    try {
      await invoke<boolean>("cancel_conversion");
      appendLog("warn", "Cancellation requested...");
    } catch (err) {
      showToast(String(err));
    }
  });

  openOutputBtn.addEventListener("click", async () => {
    const target = outputDirInput.value.trim() || state.lastOutputDir;
    if (!target) return;
    try {
      await invoke("open_output_folder", { path: target });
    } catch (err) {
      showToast(String(err));
    }
  });

  prevPageBtn.addEventListener("click", () => {
    if (state.previewIndex > 0) {
      renderPreviewAt(state.previewIndex - 1);
    }
  });

  nextPageBtn.addEventListener("click", () => {
    if (state.previewIndex < state.previews.length - 1) {
      renderPreviewAt(state.previewIndex + 1);
    }
  });

  previewPageSelect.addEventListener("change", () => {
    const idx = Number(previewPageSelect.value);
    if (!Number.isNaN(idx)) {
      renderPreviewAt(idx);
    }
  });
}

async function init(): Promise<void> {
  wireControls();
  renderQueue();
  try {
    await setupListeners();
    await refreshEnvironment();
    if (state.env && !state.env.pdfium.available && !state.pdfiumAutoAttempted) {
      state.pdfiumAutoAttempted = true;
      await downloadPdfium(true);
    }
  } catch (err) {
    showToast(`Tauri IPC unavailable (${String(err)}). Launch via Tauri desktop shell.`);
  }
}

void init();
