import initWasm, {
  blake3_hex,
  decode_static_rgba,
  encode_static_rgba,
  estimate_capacity_wasm,
  generate_xray_sample_25kb,
  pack_media_envelope,
  unpack_media_envelope,
  WasmStreamDecoder,
  WasmStreamEncoder,
} from "./wasm/focode_wasm.js";
import { initShadcnUi, refreshShadcnSelect } from "./ui.js";
import QRCode from "qrcode";

type MediaKind = "text" | "image" | "video" | "audio" | "file";

interface CapacityEstimate {
  mode: string;
  profile: string;
  ecc_level: string;
  raw_input_bytes: number;
  compressed_bytes: number;
  max_static_bytes: number | null;
  fits_static: boolean;
  suggested_mode: string | null;
  estimated_grid_size: number;
  estimated_source_blocks_k: number;
  estimated_scan_seconds: number;
}

interface GroundTruthSession {
  sessionId: string;
  mode: string;
  mediaType: string;
  filename: string | null;
  mimeType: string;
  rawBytes: number;
  encodedBytes: number;
  blake3Hex: string;
  isEnvelope: boolean;
  structuredJson: boolean;
  timestamp: number;
  lastVerification: {
    verified: boolean;
    decodedBlake3Hex: string;
    decodedBytes: number;
    elapsedMs: number;
    effectiveKbps: number;
    framesAccepted: number;
    rsCorrected: number;
    erasuresUsed: number;
  } | null;
}

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;

// UI elements
const tabSender = $<HTMLButtonElement>("tab-sender");
const tabReceiver = $<HTMLButtonElement>("tab-receiver");
const viewSender = $<HTMLElement>("view-sender");
const viewReceiver = $<HTMLElement>("view-receiver");
const gtSummary = $<HTMLSpanElement>("gt-summary");
const gtVerifyPill = $<HTMLSpanElement>("gt-verify-pill");

// Sender controls
const optModulation = $<HTMLSelectElement>("opt-modulation");
const optColors = $<HTMLSelectElement>("opt-colors");
const paletteSwatches = $<HTMLDivElement>("palette-swatches");
const paletteContrastBadge = $<HTMLSpanElement>("palette-contrast-badge");
const btnResetPalette = $<HTMLButtonElement>("btn-reset-palette");
const optAspect = $<HTMLSelectElement>("opt-aspect");
const optAnimation = $<HTMLInputElement>("opt-animation");
const optProfile = $<HTMLSelectElement>("opt-profile");
const optEcc = $<HTMLSelectElement>("opt-ecc");
const optFps = $<HTMLInputElement>("opt-fps");
const optStreamGrid = $<HTMLInputElement>("opt-stream-grid");
const optStreamGridVal = $<HTMLSpanElement>("opt-stream-grid-val");
const optAutoUpgrade = $<HTMLInputElement>("opt-auto-upgrade");
const optStructuredJson = $<HTMLInputElement>("opt-structured-json");

const mediaTabs = $<HTMLDivElement>("media-tabs");
const inputTextArea = $<HTMLDivElement>("input-text-area");
const inputFileArea = $<HTMLDivElement>("input-file-area");
const senderText = $<HTMLTextAreaElement>("sender-text");
const senderFile = $<HTMLInputElement>("sender-file");
const senderFileInfo = $<HTMLParagraphElement>("sender-file-info");
const btnLoadXray = $<HTMLButtonElement>("btn-load-xray");

const capModeLabel = $<HTMLSpanElement>("cap-mode-label");
const capStats = $<HTMLSpanElement>("cap-stats");
const capBar = $<HTMLDivElement>("cap-bar");
const capNote = $<HTMLParagraphElement>("cap-note");
const btnApplyUpgrade = $<HTMLButtonElement>("btn-apply-upgrade");

const btnEncode = $<HTMLButtonElement>("btn-encode");
const btnCompareQr = $<HTMLButtonElement>("btn-compare-qr");
const qrCompareBox = $<HTMLDivElement>("qr-compare-box");
const qrCompareMeta = $<HTMLSpanElement>("qr-compare-meta");
const qrCompareCanvas = $<HTMLCanvasElement>("qr-compare-canvas");
const qrCompareError = $<HTMLParagraphElement>("qr-compare-error");
const btnCloseQr = $<HTMLButtonElement>("btn-close-qr");
const btnStopAnim = $<HTMLButtonElement>("btn-stop-anim");
const btnFullscreen = $<HTMLButtonElement>("btn-fullscreen");
const senderError = $<HTMLParagraphElement>("sender-error");
const stageMeta = $<HTMLSpanElement>("stage-meta");
const opticalCanvas = $<HTMLCanvasElement>("optical-canvas");
const canvasWrap = $<HTMLDivElement>("canvas-wrap");
const optBrightness = $<HTMLInputElement>("opt-brightness");
const senderTelemetry = $<HTMLDivElement>("sender-telemetry");
const tMode = $<HTMLElement>("t-mode");
const tGrid = $<HTMLElement>("t-grid");
const tComp = $<HTMLElement>("t-comp");
const tDroplet = $<HTMLElement>("t-droplet");

// Receiver controls
const btnBackSender = $<HTMLButtonElement>("btn-back-sender");
const btnStartCam = $<HTMLButtonElement>("btn-start-cam");
const btnStopCam = $<HTMLButtonElement>("btn-stop-cam");
const btnResetRx = $<HTMLButtonElement>("btn-reset-rx");
const btnToggleSettings = $<HTMLButtonElement>("btn-toggle-settings");
const btnCloseSettings = $<HTMLButtonElement>("btn-close-settings");
const rxSettingsDrawer = $<HTMLElement>("rx-settings-drawer");
const rxResultModal = $<HTMLDivElement>("rx-result-modal");
const btnCloseResult = $<HTMLButtonElement>("btn-close-result");
const rxCameraSelect = $<HTMLSelectElement>("rx-camera-select");
const rxResSelect = $<HTMLSelectElement>("rx-res-select");
const rxZoomSelect = $<HTMLSelectElement>("rx-zoom-select");
const rxEvSelect = $<HTMLSelectElement>("rx-ev-select");
const rxSwapRb = $<HTMLInputElement>("rx-swap-rb");
const rxDebugMode = $<HTMLInputElement>("rx-debug-mode");
const rxDebugHud = $<HTMLElement>("rx-debug-hud");
const rxDebugStage = $<HTMLSpanElement>("rx-debug-stage");
const rxDebugSwatches = $<HTMLDivElement>("rx-debug-swatches");
const rxDebugText = $<HTMLPreElement>("rx-debug-text");
const btnCopyDebug = $<HTMLButtonElement>("btn-copy-debug");
let lastDebugDispatchMs = 0;
let lastDebugReportText = "";
const rxImageFile = $<HTMLInputElement>("rx-image-file");
const rxVideo = $<HTMLVideoElement>("rx-video");
const rxCaptureCanvas = $<HTMLCanvasElement>("rx-capture-canvas");
const rxStatusLabel = $<HTMLSpanElement>("rx-status-label");
const rxProgressText = $<HTMLSpanElement>("rx-progress-text");
const rxProgressBar = $<HTMLDivElement>("rx-progress-bar");
const rxFrames = $<HTMLElement>("rx-frames");
const rxDroplets = $<HTMLElement>("rx-droplets");
const rxCache = $<HTMLElement>("rx-cache");
const rxKbps = $<HTMLElement>("rx-kbps");
const rxSpeed = $<HTMLElement>("rx-speed");
const rxVerifyBanner = $<HTMLDivElement>("rx-verify-banner");
const rxResultMeta = $<HTMLDivElement>("rx-result-meta");
const rxPreview = $<HTMLDivElement>("rx-preview");

// State
let wasmReady = false;
let activeMedia: MediaKind = "text";
let selectedFileBytes: Uint8Array | null = null;
let selectedFileName: string | null = null;
let selectedFileMime = "application/octet-stream";
let suggestedUpgradeMode: string | null = null;

let streamEncoder: WasmStreamEncoder | null = null;
let animTimer: number | null = null;
let animPaused = false;
let streamK = 0;

interface CachedFrame {
  id: number;
  rgba: ArrayBuffer;
  width: number;
  height: number;
  sharpness: number;
}

const MAX_CACHE_FRAMES = 160;
const FAST_CAPTURE_PIXELS = 921_600; // 1280x720 for fast animated stream scanning
const HD_CAPTURE_PIXELS = 2_073_600; // Full 1920x1080 every 4th frame for dense 180x180..360x360 static codes!
const AUTO_EV_LADDER = [-0.7, -1.3, -2.0, 0.0, 0.5];
const WORKER_COUNT = Math.max(2, Math.min(6, (navigator.hardwareConcurrency || 4) - 1));

interface WorkerSlot {
  worker: Worker;
  ready: boolean;
  busy: boolean;
}

let mediaStream: MediaStream | null = null;
let scanLoopRunning = false;
let captureRafId: number | null = null;
let rxStartMs = 0;
let activeGroundTruth: GroundTruthSession | null = null;

// Multi-threaded Web Worker Pool + 60 FPS Frame Cache + Main-Thread Fountain Assembler
let workerPool: WorkerSlot[] = [];
let streamAssembler: WasmStreamDecoder | null = null;
let sharedHint: { grid_size: number; aspect: string; lens_k1: number } | null = null;
let frameSeq = 0;
let frameCache: CachedFrame[] = [];
let prevSampledLuma: Uint8Array | null = null;
let totalRejected = 0;
let totalAccepted = 0;
let consecutiveRejects = 0;
let autoEvIndex = 0;
let activeEvLabel = "+0.0 EV";
let evLocked = false;
let lastDecodeMs = 0;
let captureFps = 0;
let captureFramesInWindow = 0;
let captureWindowStart = 0;
let decodedFps = 0;
let decodedFramesInWindow = 0;
let decodedWindowStart = 0;
let rxFirstDropletMs = 0;
let liveKbps = 0;
let sessionCompleted = false;

function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(2)} KB`;
  return `${(n / (1024 * 1024)).toFixed(2)} MB`;
}

function isValidJsonObjectOrArray(text: string): boolean {
  const trimmed = text.trim();
  if (!trimmed.startsWith("{") && !trimmed.startsWith("[")) {
    return false;
  }
  try {
    JSON.parse(trimmed);
    return true;
  } catch {
    return false;
  }
}

const DEFAULT_PALETTES: Record<number, string[]> = {
  2: ["#000000", "#FFFFFF"],
  3: ["#000000", "#E01020", "#FFFFFF"],
  4: ["#000000", "#4B28FB", "#00FF40", "#FFFFFF"],
  5: ["#000000", "#FFFFFF", "#FF0000", "#00FF00", "#2850FF"],
  6: ["#000000", "#FFFFFF", "#00FF9D", "#069FFE", "#FF0000", "#DB29FF"],
  8: ["#000000", "#0000FF", "#00FF00", "#00FFFF", "#FF0000", "#FF00FF", "#FFFF00", "#FFFFFF"],
};

const customPalettes: Record<number, string[]> = {
  2: [...DEFAULT_PALETTES[2]],
  3: [...DEFAULT_PALETTES[3]],
  4: [...DEFAULT_PALETTES[4]],
  5: [...DEFAULT_PALETTES[5]],
  6: [...DEFAULT_PALETTES[6]],
  8: [...DEFAULT_PALETTES[8]],
};

function hexToRgb(hex: string): [number, number, number] {
  const clean = hex.replace("#", "").trim();
  const num = parseInt(clean.length === 3 ? clean.split("").map((c) => c + c).join("") : clean, 16);
  if (Number.isNaN(num)) return [0, 0, 0];
  return [(num >> 16) & 255, (num >> 8) & 255, num & 255];
}

function rgbToLabJs(rgb: [number, number, number]): [number, number, number] {
  const lin = (c: number) => {
    const v = c / 255;
    return v <= 0.04045 ? v / 12.92 : Math.pow((v + 0.055) / 1.055, 2.4);
  };
  const r = lin(rgb[0]);
  const g = lin(rgb[1]);
  const b = lin(rgb[2]);
  const x = (0.4124564 * r + 0.3575761 * g + 0.1804375 * b) / 0.95047;
  const y = 0.2126729 * r + 0.7151522 * g + 0.072175 * b;
  const z = (0.0193339 * r + 0.119192 * g + 0.9503041 * b) / 1.08883;
  const f = (t: number) => (t > 0.008856 ? Math.cbrt(t) : 7.787 * t + 16 / 116);
  const fx = f(x);
  const fy = f(y);
  const fz = f(z);
  return [116 * fy - 16, 500 * (fx - fy), 200 * (fy - fz)];
}

function updatePaletteContrastBadge(cols: string[]) {
  const labs = cols.map((h) => rgbToLabJs(hexToRgb(h)));
  let minDe = Infinity;
  for (let i = 0; i < labs.length; i++) {
    for (let j = i + 1; j < labs.length; j++) {
      const dl = labs[i][0] - labs[j][0];
      const da = labs[i][1] - labs[j][1];
      const db = labs[i][2] - labs[j][2];
      const de = Math.sqrt(dl * dl + da * da + db * db);
      if (de < minDe) minDe = de;
    }
  }
  const rounded = Math.round(minDe);
  const quality = rounded >= 50 ? "Excellent" : rounded >= 30 ? "Good" : "Too close!";
  paletteContrastBadge.textContent = `Min ΔE: ${rounded} (${quality})`;
  paletteContrastBadge.style.color = rounded >= 50 ? "#4ade80" : rounded >= 30 ? "#fbbf24" : "#f87171";
}

function renderPaletteSwatches() {
  const count = Number(optColors.value) || 4;
  const cols = customPalettes[count] ?? customPalettes[4];
  paletteSwatches.innerHTML = "";
  cols.forEach((hex, idx) => {
    const wrap = document.createElement("label");
    wrap.style.display = "inline-flex";
    wrap.style.alignItems = "center";
    wrap.style.gap = "3px";
    wrap.style.cursor = "pointer";
    wrap.title = `Color #${idx + 1}: ${hex} (click to customize)`;

    const input = document.createElement("input");
    input.type = "color";
    input.value = hex.toLowerCase();
    input.style.width = "28px";
    input.style.height = "22px";
    input.style.padding = "0";
    input.style.border = "1px solid #475569";
    input.style.borderRadius = "4px";
    input.style.background = "transparent";
    input.style.cursor = "pointer";
    input.addEventListener("input", () => {
      cols[idx] = input.value.toUpperCase();
      wrap.title = `Color #${idx + 1}: ${cols[idx]} (click to customize)`;
      updatePaletteContrastBadge(cols);
    });
    wrap.appendChild(input);
    paletteSwatches.appendChild(wrap);
  });
  updatePaletteContrastBadge(cols);
}

function getEncodeOptions() {
  const modulation = optModulation.value || "spatial";
  const isDark = modulation === "spatialdark";
  const isTri = modulation === "trisquare";
  const colors = Number(optColors.value) || 4;
  const selectedHex = customPalettes[colors] ?? DEFAULT_PALETTES[colors] ?? DEFAULT_PALETTES[4];
  const custom_palette = selectedHex.map(hexToRgb);
  const streamGrid = Math.max(48, Math.min(220, Math.round((Number(optStreamGrid.value) || 108) / 4) * 4));
  const isTextJson =
    activeMedia === "text" &&
    optStructuredJson.checked &&
    isValidJsonObjectOrArray(senderText.value);
  return {
    color: colors > 2,
    colors,
    custom_palette,
    aspect: optAspect.value || "square",
    modulation,
    animation: optAnimation.checked,
    profile: optProfile.value,
    ecc: optEcc.value === "auto" ? null : optEcc.value,
    auto_upgrade: optAutoUpgrade.checked,
    structured_json: isTextJson,
    compression_level: 15,
    animated_grid_size: streamGrid,
    fps: Math.max(1, Math.min(60, Number(optFps.value) || 10)),
    cell_px: isTri ? 9 : isDark ? 7 : optAnimation.checked ? (streamGrid >= 156 ? 5 : 6) : 5,
  };
}

function buildPayloadToEncode(): {
  bytes: Uint8Array;
  rawBytes: number;
  isEnvelope: boolean;
  structuredJson: boolean;
  filename: string | null;
  mimeType: string;
} | null {
  if (activeMedia === "text") {
    const text = senderText.value;
    if (!text.length) return null;
    const raw = new TextEncoder().encode(text);
    if (optStructuredJson.checked && isValidJsonObjectOrArray(text)) {
      // Valid JSON object/array: use schema-aware CBOR + crypto string compaction directly.
      return {
        bytes: raw,
        rawBytes: raw.length,
        isEnvelope: false,
        structuredJson: true,
        filename: "payload.json",
        mimeType: "application/json",
      };
    }
    // Plain text (any UTF-8 string): wrap in text MediaEnvelope with raw-bytes packing.
    const env = pack_media_envelope("text", "message.txt", "text/plain", raw);
    return {
      bytes: env,
      rawBytes: raw.length,
      isEnvelope: true,
      structuredJson: false,
      filename: "message.txt",
      mimeType: "text/plain",
    };
  }

  if (!selectedFileBytes) return null;
  const env = pack_media_envelope(
    activeMedia,
    selectedFileName ?? undefined,
    selectedFileMime,
    selectedFileBytes
  );
  return {
    bytes: env,
    rawBytes: selectedFileBytes.length,
    isEnvelope: true,
    structuredJson: false,
    filename: selectedFileName,
    mimeType: selectedFileMime,
  };
}

function drawRgbaOnCanvas(canvas: HTMLCanvasElement, rgba: Uint8Array, width: number, height: number) {
  canvas.width = width;
  canvas.height = height;
  const ctx = canvas.getContext("2d")!;
  const imgData = new ImageData(new Uint8ClampedArray(rgba), width, height);
  ctx.putImageData(imgData, 0, 0);
}

function refreshCapacityEstimate() {
  if (!wasmReady) return;
  senderError.classList.add("hidden");
  btnApplyUpgrade.classList.add("hidden");
  suggestedUpgradeMode = null;

  const built = buildPayloadToEncode();
  const opts = getEncodeOptions();
  const prefix =
    opts.modulation === "trisquare"
      ? `TRI_${opts.colors}C`
      : opts.modulation === "spatialdark"
        ? `DARK_${opts.colors}C`
        : `${opts.colors}C`;
  const modeName = `${prefix}_${opts.animation ? "ANIMATED" : "STATIC"}`;
  capModeLabel.textContent = modeName;

  if (!built) {
    capStats.textContent = "0 B";
    capBar.style.width = "0%";
    capBar.classList.remove("over");
    capNote.textContent = "Enter text or select a file to check capacity.";
    return;
  }

  try {
    const est = estimate_capacity_wasm(built.bytes, opts) as CapacityEstimate;
    if (opts.animation) {
      capStats.textContent = `${formatBytes(est.compressed_bytes)} compressed · K=${est.estimated_source_blocks_k} blocks`;
      capBar.style.width = "100%";
      capBar.classList.remove("over");
      capNote.textContent = `Unlimited capacity in Animated mode · Grid ${est.estimated_grid_size}x${est.estimated_grid_size} · Est. scan ~${est.estimated_scan_seconds.toFixed(1)}s @ ${opts.fps} FPS`;
    } else {
      const maxB = est.max_static_bytes ?? 1;
      const pct = Math.min(100, (est.compressed_bytes / maxB) * 100);
      capStats.textContent = `${formatBytes(est.compressed_bytes)} / ${formatBytes(maxB)} (${pct.toFixed(0)}%)`;
      capBar.style.width = `${pct}%`;
      if (est.fits_static) {
        capBar.classList.remove("over");
        capNote.textContent = `Fits cleanly in ${est.estimated_grid_size}x${est.estimated_grid_size} static grid (raw ${formatBytes(est.raw_input_bytes)}).`;
      } else {
        capBar.classList.add("over");
        capNote.textContent = `Exceeds ${modeName} (${opts.profile}) limit of ${formatBytes(maxB)}!`;
        if (est.suggested_mode) {
          suggestedUpgradeMode = est.suggested_mode;
          btnApplyUpgrade.textContent = `Switch to suggested mode: ${est.suggested_mode}`;
          btnApplyUpgrade.classList.remove("hidden");
        }
      }
    }
  } catch (err) {
    capNote.textContent = `Estimate note: ${String(err)}`;
  }
}

function stopAnimation() {
  if (animTimer !== null) {
    window.cancelAnimationFrame(animTimer);
    animTimer = null;
  }
  if (streamEncoder) {
    streamEncoder.free();
    streamEncoder = null;
  }
  btnStopAnim.classList.add("hidden");
}

async function publishGroundTruth(
  mode: string,
  built: NonNullable<ReturnType<typeof buildPayloadToEncode>>,
  hashHex: string
) {
  try {
    await fetch("/api/session", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        mode,
        mediaType: activeMedia,
        filename: built.filename,
        mimeType: built.mimeType,
        rawBytes: built.rawBytes,
        encodedBytes: built.bytes.length,
        blake3Hex: hashHex,
        isEnvelope: built.isEnvelope,
        structuredJson: built.structuredJson,
      }),
    });
    await pollGroundTruth();
  } catch {
    // Offline mode still works without server verification
  }
}

async function startBroadcast() {
  if (!wasmReady) return;
  stopAnimation();
  senderError.classList.add("hidden");

  const built = buildPayloadToEncode();
  if (!built) {
    senderError.textContent = "Please enter text or choose a file first.";
    senderError.classList.remove("hidden");
    return;
  }

  const opts = getEncodeOptions();
  canvasWrap.classList.toggle(
    "dark-stage",
    opts.modulation === "spatialdark" || opts.modulation === "trisquare"
  );
  try {
    if (!opts.animation) {
      const res = encode_static_rgba(built.bytes, opts) as {
        width: number;
        height: number;
        rgba: number[] | Uint8Array;
        mode: string;
        grid_size: number;
        raw_input_bytes: number;
        compressed_bytes: number;
        max_static_bytes: number;
        blake3_hex: string;
      };
      const rgba = res.rgba instanceof Uint8Array ? res.rgba : new Uint8Array(res.rgba);
      drawRgbaOnCanvas(opticalCanvas, rgba, res.width, res.height);
      senderTelemetry.classList.remove("hidden");
      btnFullscreen.classList.remove("hidden");
      tMode.textContent = res.mode;
      tGrid.textContent = `${res.grid_size}x${res.grid_size}`;
      tComp.textContent = `${formatBytes(res.compressed_bytes)}`;
      tDroplet.textContent = "Static (1/1)";
      stageMeta.textContent = `BLAKE3 ${res.blake3_hex.slice(0, 12)}…`;
      await publishGroundTruth(res.mode, built, res.blake3_hex);
    } else {
      streamEncoder = new WasmStreamEncoder(built.bytes, opts);
      const meta = streamEncoder.metadata() as {
        mode: string;
        grid_size: number;
        source_blocks_k: number;
        symbol_size: number;
        fps: number;
        raw_input_bytes: number;
        compressed_bytes: number;
        blake3_hex: string;
      };
      streamK = meta.source_blocks_k;
      animPaused = false;
      btnStopAnim.textContent = "Pause Stream";
      btnStopAnim.classList.remove("hidden");
      btnFullscreen.classList.remove("hidden");
      senderTelemetry.classList.remove("hidden");
      tMode.textContent = meta.mode;
      tGrid.textContent = `${meta.grid_size}x${meta.grid_size}`;
      tComp.textContent = `${formatBytes(meta.compressed_bytes)}`;
      stageMeta.textContent = `Streaming @ ${meta.fps} FPS · BLAKE3 ${meta.blake3_hex.slice(0, 12)}…`;

      await publishGroundTruth(meta.mode, built, meta.blake3_hex);

      const [frameW, frameH] = streamEncoder.frame_dimensions() as [number, number];
      opticalCanvas.width = frameW;
      opticalCanvas.height = frameH;
      const ctx = opticalCanvas.getContext("2d")!;

      // Infinite fountain droplet stream rendered via zero-serialization Uint8Array
      // (no 96-frame cap: supports arbitrarily large files with K > 96 cleanly!).
      let nextDroplet = 0;
      const targetIntervalMs = 1000 / Math.max(1, meta.fps);
      let lastFrameTime = 0;
      let fpsWindowStart = performance.now();
      let fpsCounter = 0;

      const renderLoop = (now: number) => {
        if (!streamEncoder) return;
        animTimer = window.requestAnimationFrame(renderLoop);
        if (animPaused) return;
        if (lastFrameTime > 0 && now - lastFrameTime < targetIntervalMs * 0.92) {
          return;
        }
        lastFrameTime = now;

        const id = nextDroplet;
        nextDroplet = (nextDroplet + 1) & 0xffff;

        const pixels = streamEncoder.render_droplet_pixels(id);
        const imgData = new ImageData(new Uint8ClampedArray(pixels), frameW, frameH);
        ctx.putImageData(imgData, 0, 0);
        tDroplet.textContent = `#${id} / K=${streamK}`;

        fpsCounter += 1;
        if (now - fpsWindowStart >= 1000) {
          const actualFps = Math.round((fpsCounter * 1000) / (now - fpsWindowStart));
          stageMeta.textContent = `Streaming @ ${actualFps}/${meta.fps} FPS · BLAKE3 ${meta.blake3_hex.slice(0, 12)}…`;
          fpsCounter = 0;
          fpsWindowStart = now;
        }
      };
      animTimer = window.requestAnimationFrame(renderLoop);
    }
  } catch (err) {
    senderError.textContent = String(err);
    senderError.classList.remove("hidden");
  }
}

// ============================================================================
// Receiver Logic (Multi-Threaded Worker Pool + 60 FPS Cache + Auto EV Tuner)
// ============================================================================

function aspectFromHeader(header: {
  magic_version: number;
  is_color?: boolean;
  reserved_flag?: boolean;
}): string {
  if (
    header.magic_version === 0x0e ||
    header.magic_version === 0x08 ||
    header.magic_version === 0x06 ||
    header.magic_version === 0x07
  ) {
    // MAGIC_COLORS3/5 & MAGIC_TRISQUARE_COLORS3/5 store aspect ratio in (is_color, reserved_flag)
    if (header.is_color && !header.reserved_flag) return "landscape";
    if (!header.is_color && header.reserved_flag) return "portrait";
    return "square";
  }
  if (header.magic_version === 0x0b || header.magic_version === 0x0f) return "landscape";
  if (header.magic_version === 0x0c || header.magic_version === 0x09) return "portrait";
  return "square";
}

function ensureWorkerPool() {
  if (workerPool.length > 0) return;

  for (let i = 0; i < WORKER_COUNT; i++) {
    const worker = new Worker(new URL("./decoder.worker.ts", import.meta.url), {
      type: "module",
    });
    const slot: WorkerSlot = { worker, ready: false, busy: false };
    worker.onmessage = async (ev: MessageEvent) => {
      const msg = ev.data;
      if (msg.type === "ready") {
        slot.ready = true;
        updateCacheDisplay();
        pumpWorkerQueue();
        return;
      }

      slot.busy = false;
      if (sessionCompleted) return;
      lastDecodeMs = msg.decodeMs ?? lastDecodeMs;

      if (msg.type === "static_completed") {
        sessionCompleted = true;
        frameCache = [];
        updateCacheDisplay();
        stopCamera(false);
        const bytes = new Uint8Array(msg.payload as ArrayBuffer);
        rxFrames.textContent = "1 / 0";
        rxDroplets.textContent = "1 / 1";
        await handleRecoveredPayload(bytes, msg.mode, 1, msg.rsCorrected, msg.erasuresUsed);
        return;
      }

      if (msg.type === "droplet") {
        if (!streamAssembler) {
          streamAssembler = new WasmStreamDecoder();
        }
        try {
          const d = msg.droplet as {
            header: {
              grid_size: number;
              magic_version: number;
              is_color?: boolean;
              reserved_flag?: boolean;
            };
            symbol_bytes: number[] | Uint8Array;
            used_k1: number;
          };
          // Share locked geometry hint across ALL worker threads for sub-ms header decode!
          sharedHint = {
            grid_size: d.header.grid_size,
            aspect: aspectFromHeader(d.header),
            lens_k1: d.used_k1,
          };

          const prog = streamAssembler.push_predecoded_droplet(msg.droplet) as {
            mode: string | null;
            frames_accepted: number;
            unique_droplets: number;
            required_blocks_k: number;
            progress_pct: number;
            total_rs_corrected: number;
            total_erasures_used: number;
            completed: boolean;
          };

          const now = performance.now();
          if (rxFirstDropletMs === 0) {
            rxFirstDropletMs = now;
            decodedWindowStart = now;
            decodedFramesInWindow = 0;
          }
          decodedFramesInWindow += 1;
          if (now - decodedWindowStart >= 500) {
            decodedFps = Math.round((decodedFramesInWindow * 1000) / (now - decodedWindowStart));
            decodedFramesInWindow = 0;
            decodedWindowStart = now;
          }
          const symLen = d.symbol_bytes?.length ?? 0;
          const elapsedSec = Math.max(0.15, (now - rxFirstDropletMs) / 1000);
          liveKbps = (prog.unique_droplets * symLen) / 1024 / elapsedSec;

          totalAccepted = prog.frames_accepted;
          consecutiveRejects = 0;
          evLocked = true;

          rxStatusLabel.textContent = `${prog.mode ?? "STREAM"} · ${WORKER_COUNT}T · ${activeEvLabel}`;
          rxProgressText.textContent = `${prog.progress_pct.toFixed(0)}%`;
          rxProgressBar.style.width = `${prog.progress_pct}%`;
          rxFrames.textContent = `${totalAccepted}/${totalRejected}`;
          rxDroplets.textContent = `${prog.unique_droplets} / ${prog.required_blocks_k}`;
          rxSpeed.textContent = `${liveKbps.toFixed(1)} KB/s`;
          rxKbps.textContent = `${decodedFps} / ${captureFps} fps`;

          if (prog.completed) {
            const finished = streamAssembler.try_finish();
            if (finished) {
              sessionCompleted = true;
              frameCache = [];
              updateCacheDisplay();
              stopCamera(false);
              await handleRecoveredPayload(
                finished,
                prog.mode ?? "ANIMATED",
                prog.frames_accepted,
                prog.total_rs_corrected,
                prog.total_erasures_used
              );
              return;
            }
          }
        } catch {
          totalRejected += 1;
        }
        updateCacheDisplay();
        pumpWorkerQueue();
        return;
      }

      if (msg.type === "rejected") {
        totalRejected += 1;
        consecutiveRejects += 1;
        // Safety net: if a locked geometry hint rejects 12 consecutive frames (e.g. sender switched mode),
        // release the hint so workers immediately re-acquire the new geometry.
        if (sharedHint !== null && consecutiveRejects >= 12) {
          sharedHint = null;
        }
        const rawErr = typeof msg.error === "string" ? msg.error : "rejected";
        const shortErr = rawErr
          .replace(/^vision decode error:\s*/i, "")
          .replace(/^reed-solomon ecc error:\s*/i, "")
          .replace(/^Error:\s*/i, "");
        rxFrames.textContent = `${totalAccepted}/${totalRejected}`;
        rxKbps.textContent = `${decodedFps} / ${captureFps} fps`;
        if (!scanLoopRunning && frameCache.length > 0) {
          rxStatusLabel.textContent = `Draining ${frameCache.length} cached frames...`;
        } else {
          rxStatusLabel.textContent = `Rej: ${shortErr}`;
        }
        if (msg.diagnostic && rxDebugMode.checked) {
          renderDebugDiagnostic(msg.diagnostic, shortErr);
        }
        updateCacheDisplay();
        pumpWorkerQueue();
      }
    };
    worker.postMessage({ type: "init" });
    workerPool.push(slot);
  }
}

function renderDebugDiagnostic(diag: any, shortErr: string) {
  if (!diag) return;
  const stage = String(diag.stage || "UNKNOWN");
  rxDebugStage.textContent = stage;
  rxDebugStage.classList.remove("ok", "err");
  if (stage === "OK") {
    rxDebugStage.classList.add("ok");
  } else {
    rxDebugStage.classList.add("err");
  }

  rxDebugSwatches.innerHTML = "";
  const lines: string[] = [];
  if (diag.grid_w > 0) {
    lines.push(
      `Frame: ${diag.colors}c ${diag.modulation} ${diag.grid_w}x${diag.grid_h} | ECC:${diag.ecc} | unit=${Number(diag.unit_px || 0).toFixed(1)}px k1=${Number(diag.lens_k1 || 0).toFixed(3)}`
    );
  } else {
    lines.push(`Stage failed: ${stage} (unit=${Number(diag.unit_px || 0).toFixed(1)}px)`);
  }

  const ts = diag.trisquare;
  if (ts) {
    const pal: number[][] = Array.isArray(ts.measured_palette_rgb) ? ts.measured_palette_rgb : [];
    pal.forEach((rgb, idx) => {
      const chip = document.createElement("span");
      chip.className = "debug-swatch";
      const box = document.createElement("span");
      box.className = "debug-swatch-box";
      box.style.background = `rgb(${rgb[0]},${rgb[1]},${rgb[2]})`;
      chip.append(box, document.createTextNode(`c${idx}`));
      rxDebugSwatches.appendChild(chip);
    });

    const rp = Array.isArray(ts.min_raw_pair) ? `c${ts.min_raw_pair[0]}↔c${ts.min_raw_pair[1]}` : "";
    const np = Array.isArray(ts.min_norm_pair) ? `c${ts.min_norm_pair[0]}↔c${ts.min_norm_pair[1]}` : "";
    lines.push(
      `Calib: bg=${ts.bg_luma.toFixed(2)} minLit=${ts.min_lit_luma.toFixed(2)} wht=${ts.white_luma.toFixed(2)} | patch=${ts.patches_ok}/${ts.patches_total}`
    );
    lines.push(
      `MinΔE: raw=${ts.min_raw_de.toFixed(1)} (${rp}) | norm=${ts.min_norm_de.toFixed(1)} (${np})`
    );
    lines.push(
      `Cells: blk=${ts.pct_black.toFixed(1)}% sq=${ts.pct_square.toFixed(1)}% tri=${ts.pct_triangle.toFixed(1)}%`
    );
    lines.push(
      `Uncert: shape=${ts.pct_low_shape_conf.toFixed(1)}% color=${ts.pct_low_color_conf.toFixed(1)}% ovf=${ts.pct_overflow_groups.toFixed(1)}%`
    );
    lines.push(
      `RS: ${ts.rs_blocks_ok}/${ts.rs_blocks_total} blocks OK | lowByte=${ts.pct_low_byte_conf.toFixed(1)}% | corr=${ts.rs_corrected} era=${ts.rs_erasures}`
    );
  }
  if (diag.error || shortErr) {
    lines.push(`Err: ${diag.error || shortErr}`);
  }
  lastDebugReportText = lines.join("\n");
  rxDebugText.textContent = lastDebugReportText;
}

function updateCacheDisplay() {
  const readyCount = workerPool.filter((w) => w.ready).length;
  rxCache.textContent = `${readyCount}T · ${frameCache.length}/${MAX_CACHE_FRAMES}`;
}

function pumpWorkerQueue() {
  if (sessionCompleted || frameCache.length === 0) return;

  for (const slot of workerPool) {
    if (!slot.ready || slot.busy) continue;
    if (frameCache.length === 0) break;

    // Pick the sharpest frame among the newest 6 cached frames
    const windowStart = Math.max(0, frameCache.length - 6);
    let bestIdx = frameCache.length - 1;
    for (let i = windowStart; i < frameCache.length; i++) {
      if (frameCache[i].sharpness > frameCache[bestIdx].sharpness) {
        bestIdx = i;
      }
    }
    const [item] = frameCache.splice(bestIdx, 1);
    const nowMs = performance.now();
    const runDiag = rxDebugMode.checked && nowMs - lastDebugDispatchMs >= 450;
    if (runDiag) lastDebugDispatchMs = nowMs;
    slot.busy = true;
    slot.worker.postMessage(
      {
        type: "decode",
        id: item.id,
        rgba: item.rgba,
        width: item.width,
        height: item.height,
        hint: sharedHint,
        debug: runDiag,
      },
      [item.rgba]
    );
  }
  updateCacheDisplay();
}

/**
 * Fast sampled frame difference & Laplacian-like sharpness metric on a 64x64 grid
 * to skip duplicate frames and prioritize sharp, non-blurred frames in the cache.
 */
function analyzeFrameQuick(rgba: Uint8ClampedArray, w: number, h: number): {
  diff: number;
  sharpness: number;
} {
  const stepX = Math.max(1, Math.floor(w / 48));
  const stepY = Math.max(1, Math.floor(h / 48));
  const samples = new Uint8Array(48 * 48);
  let idx = 0;
  let sharpAcc = 0;

  for (let gy = 0; gy < 48; gy++) {
    const y = gy * stepY;
    for (let gx = 0; gx < 48; gx++) {
      const x = gx * stepX;
      const p = (y * w + x) * 4;
      const luma = (rgba[p] * 77 + rgba[p + 1] * 150 + rgba[p + 2] * 29) >> 8;
      samples[idx] = luma;
      if (gx > 0) sharpAcc += Math.abs(luma - samples[idx - 1]);
      if (gy > 0) sharpAcc += Math.abs(luma - samples[idx - 48]);
      idx++;
    }
  }

  let diff = 100;
  if (prevSampledLuma) {
    let acc = 0;
    for (let i = 0; i < samples.length; i++) {
      acc += Math.abs(samples[i] - prevSampledLuma[i]);
    }
    diff = acc / samples.length;
  }
  prevSampledLuma = samples;
  return { diff, sharpness: sharpAcc / samples.length };
}

function resetReceiverSession() {
  ensureWorkerPool();
  if (streamAssembler) {
    streamAssembler.free();
  }
  streamAssembler = new WasmStreamDecoder();
  sharedHint = null;
  sessionCompleted = false;
  frameCache = [];
  prevSampledLuma = null;
  totalAccepted = 0;
  totalRejected = 0;
  consecutiveRejects = 0;
  autoEvIndex = 0;
  evLocked = false;
  captureFps = 0;
  captureFramesInWindow = 0;
  captureWindowStart = performance.now();
  decodedFps = 0;
  decodedFramesInWindow = 0;
  decodedWindowStart = performance.now();
  rxFirstDropletMs = 0;
  liveKbps = 0;

  rxStartMs = performance.now();
  rxStatusLabel.textContent = `Ready (${WORKER_COUNT}T)`;
  rxProgressText.textContent = "0%";
  rxProgressBar.style.width = "0%";
  rxFrames.textContent = "0/0";
  rxDroplets.textContent = "0 / 0";
  updateCacheDisplay();
  rxSpeed.textContent = "0.0 KB/s";
  rxKbps.textContent = "0 / 0 fps";
  rxVerifyBanner.classList.add("hidden");
  rxResultModal.classList.add("hidden");
  rxResultMeta.textContent = "Waiting for optical decode...";
  rxPreview.innerHTML = "";
}

async function handleRecoveredPayload(
  payload: Uint8Array,
  mode: string,
  framesAccepted: number,
  rsCorrected: number,
  erasuresUsed: number
) {
  const elapsedMs = Math.max(1, performance.now() - (rxFirstDropletMs > 0 ? rxFirstDropletMs : rxStartMs));
  const effectiveKbps = (payload.length / 1024) / (elapsedMs / 1000);
  const hashHex = blake3_hex(payload);

  rxStatusLabel.textContent = `Done (${mode})`;
  rxProgressText.textContent = "100%";
  rxProgressBar.style.width = "100%";
  rxSpeed.textContent = `${effectiveKbps.toFixed(1)} KB/s`;
  rxResultMeta.textContent = `Recovered ${formatBytes(payload.length)} in ${(elapsedMs / 1000).toFixed(2)}s (${effectiveKbps.toFixed(1)} KB/s) · BLAKE3 ${hashHex.slice(0, 16)}…`;
  rxSettingsDrawer.classList.add("hidden");
  rxResultModal.classList.remove("hidden");

  // Verify against LAN server ground truth!
  try {
    const resp = await fetch("/api/session/verify", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        decodedBlake3Hex: hashHex,
        decodedBytes: payload.length,
        elapsedMs,
        effectiveKbps,
        framesAccepted,
        rsCorrected,
        erasuresUsed,
      }),
    });
    const data = (await resp.json()) as {
      verified: boolean;
      expectedBlake3Hex: string | null;
      expectedBytes: number | null;
    };
    rxVerifyBanner.classList.remove("hidden", "ok", "err");
    if (data.expectedBlake3Hex === null) {
      rxVerifyBanner.classList.add("ok");
      rxVerifyBanner.textContent = `Decoded cleanly (offline mode — no sender ground truth on server). BLAKE3: ${hashHex.slice(0, 16)}…`;
    } else if (data.verified) {
      rxVerifyBanner.classList.add("ok");
      rxVerifyBanner.textContent = `VERIFIED 100% BIT-EXACT MATCH WITH SENDER GROUND TRUTH! (${formatBytes(payload.length)}, ${effectiveKbps.toFixed(1)} KB/s)`;
    } else {
      rxVerifyBanner.classList.add("err");
      rxVerifyBanner.textContent = `GROUND-TRUTH MISMATCH! Expected ${data.expectedBlake3Hex.slice(0, 12)} (${data.expectedBytes} B), got ${hashHex.slice(0, 12)} (${payload.length} B)`;
    }
    await pollGroundTruth();
  } catch {
    // Ignore network errors
  }

  renderRecoveredPreview(payload);
}

function renderRecoveredPreview(payload: Uint8Array) {
  rxPreview.innerHTML = "";

  // Attempt to unpack MediaEnvelope first.
  try {
    const env = unpack_media_envelope(payload) as {
      media_type: string;
      filename: string | null;
      mime_type: string;
      payload: number[] | Uint8Array;
    };
    const inner = new Uint8Array(env.payload);
    const blob = new Blob([inner], { type: env.mime_type || "application/octet-stream" });
    const url = URL.createObjectURL(blob);

    const header = document.createElement("div");
    header.className = "action-row";
    header.style.marginBottom = "10px";
    const info = document.createElement("span");
    info.className = "muted";
    info.textContent = `Type: ${env.media_type.toUpperCase()} · ${env.filename ?? "unnamed"} · ${formatBytes(inner.length)}`;
    const dl = document.createElement("a");
    dl.href = url;
    dl.download = env.filename ?? `recovered.${env.media_type}`;
    dl.textContent = "Download File";
    dl.className = "tab-btn active";
    dl.style.textDecoration = "none";
    header.append(info, dl);
    rxPreview.appendChild(header);

    if (env.media_type === "text") {
      const pre = document.createElement("pre");
      pre.textContent = new TextDecoder().decode(inner);
      rxPreview.appendChild(pre);
    } else if (env.media_type === "image") {
      const img = document.createElement("img");
      img.src = url;
      rxPreview.appendChild(img);
    } else if (env.media_type === "audio") {
      const audio = document.createElement("audio");
      audio.controls = true;
      audio.src = url;
      rxPreview.appendChild(audio);
    } else if (env.media_type === "video") {
      const video = document.createElement("video");
      video.controls = true;
      video.src = url;
      rxPreview.appendChild(video);
    }
    return;
  } catch {
    // Not a MediaEnvelope: likely raw JSON or binary payload!
  }

  const text = new TextDecoder().decode(payload);
  const blob = new Blob([new Uint8Array(payload)], { type: "application/json" });
  const dl = document.createElement("a");
  dl.href = URL.createObjectURL(blob);
  dl.download = "recovered_payload.json";
  dl.textContent = "Download Payload";
  dl.className = "tab-btn active";
  dl.style.textDecoration = "none";
  dl.style.display = "inline-block";
  dl.style.marginBottom = "10px";
  rxPreview.appendChild(dl);

  const pre = document.createElement("pre");
  try {
    pre.textContent = JSON.stringify(JSON.parse(text), null, 2);
  } catch {
    pre.textContent = text.slice(0, 8000);
  }
  rxPreview.appendChild(pre);
}

/**
 * Score a rear camera label to prefer the primary 1x main wide lens over
 * ultra-wide (0.5x/0.6x), macro, depth, or front cameras on Android/iOS.
 */
function scoreRearCamera(device: MediaDeviceInfo, index: number): number {
  const label = (device.label || "").toLowerCase();
  if (!label) return 10 - index;
  // Strongly deprioritize front cameras
  if (label.includes("front") || label.includes("user") || label.includes("selfie")) {
    return -1000;
  }
  let score = 0;
  if (label.includes("back") || label.includes("rear") || label.includes("environment")) {
    score += 100;
  }
  // On Android Chrome, "camera2 0, facing back" is almost always the primary 1x main lens
  if (/\bcamera2\s+0\b/.test(label) || /\bcamera\s+0\b/.test(label)) {
    score += 80;
  }
  if (label.includes("main") || label.includes("primary") || label.includes("standard")) {
    score += 50;
  }
  // Penalize ultra-wide, macro, depth, IR, and telephoto auxiliary lenses
  if (
    label.includes("ultra") ||
    label.includes("0.5") ||
    label.includes("0.6") ||
    label.includes("super wide") ||
    label.includes("wide-angle") && label.includes("ultra")
  ) {
    score -= 120;
  }
  if (label.includes("macro") || label.includes("depth") || label.includes("tof") || label.includes("ir")) {
    score -= 150;
  }
  if (label.includes("tele")) {
    score -= 40;
  }
  // Slightly prefer earlier rear camera IDs (0 is usually main, 2/3/4 are ultra-wide/macro)
  score -= index * 3;
  return score;
}

async function populateCameraList(activeDeviceId?: string): Promise<MediaDeviceInfo[]> {
  const devices = await navigator.mediaDevices.enumerateDevices();
  const videoInputs = devices.filter((d) => d.kind === "videoinput");

  const prevValue = activeDeviceId ?? rxCameraSelect.value;
  rxCameraSelect.innerHTML = `<option value="">Auto (Main Back Camera)</option>`;
  videoInputs.forEach((dev, idx) => {
    const opt = document.createElement("option");
    opt.value = dev.deviceId;
    opt.textContent = dev.label || `Camera ${idx + 1}`;
    if (dev.deviceId === prevValue) {
      opt.selected = true;
    }
    rxCameraSelect.appendChild(opt);
  });
  refreshShadcnSelect(rxCameraSelect);
  return videoInputs;
}

async function applyCameraTrackTweaks(track: MediaStreamTrack, overrideEv?: number) {
  try {
    const caps = (track.getCapabilities?.() ?? {}) as Record<string, unknown>;
    const advanced: Record<string, unknown> = {};

    // Only apply zoom if user changed it away from 1.0x
    const desiredZoom = Number(rxZoomSelect.value) || 1;
    if (
      desiredZoom !== 1 &&
      caps.zoom &&
      typeof caps.zoom === "object" &&
      "min" in caps.zoom &&
      "max" in caps.zoom
    ) {
      const z = caps.zoom as { min: number; max: number };
      advanced.zoom = Math.max(z.min, Math.min(z.max, desiredZoom));
    }

    // Enable continuous autofocus when supported for razor-sharp scanning
    if (Array.isArray(caps.focusMode) && caps.focusMode.includes("continuous")) {
      advanced.focusMode = "continuous";
    }

    // Apply selected EV compensation (defaults to 0.0 EV)
    const evSetting = overrideEv !== undefined ? overrideEv : Number(rxEvSelect.value) || 0;
    if (
      caps.exposureCompensation &&
      typeof caps.exposureCompensation === "object" &&
      "min" in caps.exposureCompensation &&
      "max" in caps.exposureCompensation
    ) {
      const ev = caps.exposureCompensation as { min: number; max: number };
      const clamped = Math.max(ev.min, Math.min(ev.max, evSetting));
      advanced.exposureCompensation = clamped;
      activeEvLabel = `${clamped >= 0 ? "+" : ""}${clamped.toFixed(1)} EV`;
    } else {
      activeEvLabel = `${evSetting >= 0 ? "+" : ""}${evSetting.toFixed(1)} EV`;
    }

    if (Object.keys(advanced).length > 0) {
      await track.applyConstraints({ advanced: [advanced as MediaTrackConstraintSet] });
    }
  } catch {
    // Ignore unsupported constraint errors on older browsers
  }
}

function getCameraVideoConstraints(): MediaTrackConstraints {
  switch (rxResSelect.value) {
    case "4k30":
      return { width: { ideal: 3840 }, height: { ideal: 2160 }, frameRate: { ideal: 30 } };
    case "1440p60":
      return { width: { ideal: 2560 }, height: { ideal: 1440 }, frameRate: { ideal: 60 } };
    case "1440p30":
      return { width: { ideal: 2560 }, height: { ideal: 1440 }, frameRate: { ideal: 30 } };
    case "720p30":
      return { width: { ideal: 1280 }, height: { ideal: 720 }, frameRate: { ideal: 30 } };
    case "720p60":
      return { width: { ideal: 1280 }, height: { ideal: 720 }, frameRate: { ideal: 60 } };
    case "1080p30":
      return { width: { ideal: 1920 }, height: { ideal: 1080 }, frameRate: { ideal: 30 } };
    default:
      // 1920x1080 @ 60fps: strongest default capture mode for both dense static & high-FPS streams
      return { width: { ideal: 1920 }, height: { ideal: 1080 }, frameRate: { ideal: 60 } };
  }
}

async function openCameraStream(explicitDeviceId?: string): Promise<MediaStream> {
  const baseVideo = getCameraVideoConstraints();

  if (explicitDeviceId) {
    return navigator.mediaDevices.getUserMedia({
      video: { ...baseVideo, deviceId: { exact: explicitDeviceId } },
      audio: false,
    });
  }

  // Step 1: Warmup open at default 640x480 so browser unlocks labels & transitions HAL resolution
  // when re-opening at 720p/1080p (mirrors webcamtests.com's resolution-switch reset).
  let stream = await navigator.mediaDevices.getUserMedia({
    video: { width: { ideal: 640 }, height: { ideal: 480 }, facingMode: { ideal: "environment" } },
    audio: false,
  });

  // Step 2: Inspect all cameras, close warmup stream, wait 120ms for HAL release, then open target.
  const currentTrack = stream.getVideoTracks()[0];
  const currentId = currentTrack?.getSettings?.().deviceId;
  const cameras = await populateCameraList(currentId);

  const ranked = cameras
    .map((dev, idx) => ({ dev, score: scoreRearCamera(dev, idx) }))
    .sort((a, b) => b.score - a.score);

  const best = ranked[0];
  const targetId = best && best.score > 0 && best.dev.deviceId ? best.dev.deviceId : currentId;
  if (targetId) {
    for (const t of stream.getTracks()) t.stop();
    await new Promise((r) => setTimeout(r, 120));
    stream = await navigator.mediaDevices.getUserMedia({
      video: { ...baseVideo, deviceId: { exact: targetId } },
      audio: false,
    });
    await populateCameraList(targetId);
  }

  return stream;
}

async function startCamera(explicitDeviceId?: string) {
  try {
    stopCamera(true);
    resetReceiverSession();
    const chosenId = explicitDeviceId ?? (rxCameraSelect.value || undefined);
    mediaStream = await openCameraStream(chosenId);

    const track = mediaStream.getVideoTracks()[0];
    if (track) {
      await applyCameraTrackTweaks(track);
      const activeId = track.getSettings?.().deviceId;
      if (activeId) {
        await populateCameraList(activeId);
      }
      rxStatusLabel.textContent = `Camera: ${track.label || "Active"} (${activeEvLabel})`;
    }

    rxVideo.srcObject = mediaStream;
    await rxVideo.play();
    btnStartCam.classList.add("hidden");
    btnStopCam.classList.remove("hidden");
    scanLoopRunning = true;

    // High-speed 60 FPS capture loop synced to camera frames via requestVideoFrameCallback
    // (fallback to requestAnimationFrame). Preserves camera aspect ratio (supports 1:1, 16:9, 9:16)
    // scaled to ~640k pixels for blazing-fast multi-worker WASM decoding!
    const ctx = rxCaptureCanvas.getContext("2d", { willReadFrequently: true })!;
    captureWindowStart = performance.now();
    captureFramesInWindow = 0;

    const captureFrame = () => {
      if (!scanLoopRunning || sessionCompleted) return;
      if (rxVideo.readyState >= 2 && rxVideo.videoWidth > 0) {
        const vw = rxVideo.videoWidth;
        const vh = rxVideo.videoHeight;
        // Respect user-selected high-resolution modes (4K / 1440p) without downscaling!
        const resChoice = rxResSelect.value;
        let pixelBudget: number;
        if (resChoice === "4k30") {
          pixelBudget = 8_294_400; // Full 3840x2160
        } else if (resChoice === "1440p60" || resChoice === "1440p30") {
          pixelBudget = 3_686_400; // Full 2560x1440
        } else {
          const useHd =
            (sharedHint === null && frameSeq % 3 === 0) ||
            (sharedHint !== null && sharedHint.grid_size >= 136);
          pixelBudget = useHd ? HD_CAPTURE_PIXELS : FAST_CAPTURE_PIXELS;
        }
        const scale = Math.min(1.0, Math.sqrt(pixelBudget / (vw * vh)));
        const outW = Math.max(320, Math.round((vw * scale) / 2) * 2);
        const outH = Math.max(320, Math.round((vh * scale) / 2) * 2);

        if (rxCaptureCanvas.width !== outW || rxCaptureCanvas.height !== outH) {
          rxCaptureCanvas.width = outW;
          rxCaptureCanvas.height = outH;
        }
        ctx.drawImage(rxVideo, 0, 0, vw, vh, 0, 0, outW, outH);
        const imgData = ctx.getImageData(0, 0, outW, outH);
        if (rxSwapRb.checked) {
          const d = imgData.data;
          for (let i = 0; i < d.length; i += 4) {
            const tmp = d[i];
            d[i] = d[i + 2];
            d[i + 2] = tmp;
          }
        }

        captureFramesInWindow += 1;
        const now = performance.now();
        if (now - captureWindowStart >= 500) {
          captureFps = Math.round((captureFramesInWindow * 1000) / (now - captureWindowStart));
          captureFramesInWindow = 0;
          captureWindowStart = now;
        }

        const { diff, sharpness } = analyzeFrameQuick(imgData.data, outW, outH);
        if (diff > 2.0 || frameCache.length === 0) {
          if (frameCache.length >= MAX_CACHE_FRAMES) {
            let dropIdx = 0;
            const limit = Math.floor(frameCache.length / 2);
            for (let i = 1; i < limit; i++) {
              if (frameCache[i].sharpness < frameCache[dropIdx].sharpness) {
                dropIdx = i;
              }
            }
            frameCache.splice(dropIdx, 1);
          }
          frameCache.push({
            id: ++frameSeq,
            rgba: imgData.data.buffer,
            width: outW,
            height: outH,
            sharpness,
          });
          updateCacheDisplay();
          pumpWorkerQueue();
        }
      }

      if (scanLoopRunning && !sessionCompleted) {
        const vAny = rxVideo as HTMLVideoElement & {
          requestVideoFrameCallback?: (cb: () => void) => number;
        };
        if (typeof vAny.requestVideoFrameCallback === "function") {
          captureRafId = vAny.requestVideoFrameCallback(captureFrame);
        } else {
          captureRafId = window.requestAnimationFrame(captureFrame);
        }
      }
    };

    const vAny = rxVideo as HTMLVideoElement & {
      requestVideoFrameCallback?: (cb: () => void) => number;
    };
    if (typeof vAny.requestVideoFrameCallback === "function") {
      captureRafId = vAny.requestVideoFrameCallback(captureFrame);
    } else {
      captureRafId = window.requestAnimationFrame(captureFrame);
    }
  } catch (err) {
    rxStatusLabel.textContent = `Camera error: ${String(err)}`;
  }
}

function stopCamera(clearCache = false) {
  scanLoopRunning = false;
  if (captureRafId !== null) {
    const vAny = rxVideo as HTMLVideoElement & {
      cancelVideoFrameCallback?: (id: number) => void;
    };
    if (typeof vAny.cancelVideoFrameCallback === "function") {
      try {
        vAny.cancelVideoFrameCallback(captureRafId);
      } catch {
        window.cancelAnimationFrame(captureRafId);
      }
    } else {
      window.cancelAnimationFrame(captureRafId);
    }
    captureRafId = null;
  }
  if (mediaStream) {
    for (const t of mediaStream.getTracks()) t.stop();
    mediaStream = null;
  }
  rxVideo.srcObject = null;
  btnStartCam.classList.remove("hidden");
  btnStopCam.classList.add("hidden");
  if (clearCache) {
    frameCache = [];
    updateCacheDisplay();
  } else if (frameCache.length > 0 && !sessionCompleted) {
    rxStatusLabel.textContent = `Camera stopped — draining ${frameCache.length} cached frames (${WORKER_COUNT}T)...`;
    pumpWorkerQueue();
  }
}

async function decodeUploadedImage(file: File) {
  resetReceiverSession();
  const bmp = await createImageBitmap(file);
  rxCaptureCanvas.width = bmp.width;
  rxCaptureCanvas.height = bmp.height;
  const ctx = rxCaptureCanvas.getContext("2d", { willReadFrequently: true })!;
  ctx.drawImage(bmp, 0, 0);
  const imgData = ctx.getImageData(0, 0, bmp.width, bmp.height);
  try {
    const dec = decode_static_rgba(new Uint8Array(imgData.data.buffer), bmp.width, bmp.height) as {
      payload: number[] | Uint8Array;
      mode: string;
      rs_symbols_corrected: number;
      erasures_used: number;
    };
    const bytes = dec.payload instanceof Uint8Array ? dec.payload : new Uint8Array(dec.payload);
    rxFrames.textContent = "1 / 0";
    rxDroplets.textContent = "1 / 1";
    rxCache.textContent = "Photo";
    await handleRecoveredPayload(bytes, dec.mode, 1, dec.rs_symbols_corrected, dec.erasures_used);
  } catch (err) {
    rxStatusLabel.textContent = `Static decode failed: ${String(err)}`;
  }
}

async function pollGroundTruth() {
  try {
    const res = await fetch("/api/session");
    const data = (await res.json()) as { session: GroundTruthSession | null };
    activeGroundTruth = data.session;
    if (!activeGroundTruth) {
      gtSummary.textContent = "No active broadcast registered on server yet.";
      gtVerifyPill.classList.add("hidden");
      return;
    }
    const s = activeGroundTruth;
    gtSummary.textContent = `${s.mode} · ${s.mediaType.toUpperCase()} (${s.filename ?? "data"}, ${formatBytes(s.rawBytes)}) · BLAKE3 ${s.blake3Hex.slice(0, 12)}…`;
    if (s.lastVerification) {
      gtVerifyPill.classList.remove("hidden", "ok", "err");
      if (s.lastVerification.verified) {
        gtVerifyPill.classList.add("ok");
        gtVerifyPill.textContent = `VERIFIED (${s.lastVerification.effectiveKbps.toFixed(1)} KB/s)`;
      } else {
        gtVerifyPill.classList.add("err");
        gtVerifyPill.textContent = "MISMATCH";
      }
    } else {
      gtVerifyPill.classList.add("hidden");
    }
  } catch {
    // Ignore polling failure
  }
}

// ============================================================================
// Wire Events & Bootstrap WASM
// ============================================================================

function switchToSender() {
  tabSender.classList.add("active");
  tabReceiver.classList.remove("active");
  viewSender.classList.remove("hidden");
  viewReceiver.classList.add("hidden");
  document.body.classList.remove("receiver-active");
  rxSettingsDrawer.classList.add("hidden");
  stopCamera();
}

function switchToReceiver() {
  tabReceiver.classList.add("active");
  tabSender.classList.remove("active");
  viewReceiver.classList.remove("hidden");
  viewSender.classList.add("hidden");
  document.body.classList.add("receiver-active");
  stopAnimation();
}

tabSender.addEventListener("click", switchToSender);
btnBackSender.addEventListener("click", switchToSender);
tabReceiver.addEventListener("click", switchToReceiver);

btnToggleSettings.addEventListener("click", (e) => {
  e.stopPropagation();
  rxSettingsDrawer.classList.toggle("hidden");
});
rxDebugMode.addEventListener("change", () => {
  rxDebugHud.classList.toggle("hidden", !rxDebugMode.checked);
  if (rxDebugMode.checked && !lastDebugReportText) {
    rxDebugStage.textContent = "WAITING";
    rxDebugText.textContent = "Point camera at FoCode...";
  }
});
btnCopyDebug.addEventListener("click", async () => {
  if (!lastDebugReportText) return;
  try {
    await navigator.clipboard.writeText(lastDebugReportText);
    btnCopyDebug.textContent = "Copied!";
    setTimeout(() => {
      btnCopyDebug.textContent = "Copy";
    }, 1200);
  } catch {
    // Ignore clipboard error
  }
});
btnCloseSettings.addEventListener("click", () => {
  rxSettingsDrawer.classList.add("hidden");
});
btnCloseResult.addEventListener("click", () => {
  rxResultModal.classList.add("hidden");
  resetReceiverSession();
  startCamera();
});
document.addEventListener("click", (e) => {
  if (
    !rxSettingsDrawer.classList.contains("hidden") &&
    !rxSettingsDrawer.contains(e.target as Node) &&
    !btnToggleSettings.contains(e.target as Node)
  ) {
    rxSettingsDrawer.classList.add("hidden");
  }
});

mediaTabs.addEventListener("click", (e) => {
  const btn = (e.target as HTMLElement).closest<HTMLButtonElement>(".media-btn");
  if (!btn) return;
  activeMedia = btn.dataset.media as MediaKind;
  for (const b of mediaTabs.querySelectorAll(".media-btn")) b.classList.remove("active");
  btn.classList.add("active");

  if (activeMedia === "text") {
    inputTextArea.classList.remove("hidden");
    inputFileArea.classList.add("hidden");
  } else {
    inputTextArea.classList.add("hidden");
    inputFileArea.classList.remove("hidden");
    senderFile.accept =
      activeMedia === "image"
        ? "image/*"
        : activeMedia === "video"
          ? "video/*"
          : activeMedia === "audio"
            ? "audio/*"
            : "*/*";
  }
  refreshCapacityEstimate();
});

senderFile.addEventListener("change", async () => {
  const f = senderFile.files?.[0];
  if (!f) return;
  selectedFileBytes = new Uint8Array(await f.arrayBuffer());
  selectedFileName = f.name;
  selectedFileMime = f.type || "application/octet-stream";
  senderFileInfo.textContent = `${f.name} (${formatBytes(f.size)}, ${selectedFileMime})`;
  refreshCapacityEstimate();
});

btnLoadXray.addEventListener("click", () => {
  if (!wasmReady) return;
  const sample = generate_xray_sample_25kb();
  senderText.value = new TextDecoder().decode(sample);
  optStructuredJson.checked = true;
  refreshCapacityEstimate();
});

btnApplyUpgrade.addEventListener("click", () => {
  if (!suggestedUpgradeMode) return;
  if (suggestedUpgradeMode.includes("COLOR")) {
    optColors.value = "8";
    refreshShadcnSelect(optColors);
  }
  if (suggestedUpgradeMode.includes("ANIMATED")) optAnimation.checked = true;
  renderPaletteSwatches();
  refreshCapacityEstimate();
});

optModulation.addEventListener("change", () => {
  renderPaletteSwatches();
  refreshCapacityEstimate();
});
optColors.addEventListener("change", () => {
  renderPaletteSwatches();
  refreshCapacityEstimate();
});
btnResetPalette.addEventListener("click", () => {
  const count = Number(optColors.value) || 4;
  if (DEFAULT_PALETTES[count]) {
    customPalettes[count] = [...DEFAULT_PALETTES[count]];
  }
  renderPaletteSwatches();
});

optStreamGrid.addEventListener("input", () => {
  const v = Number(optStreamGrid.value) || 108;
  optStreamGridVal.textContent = `${v} × ${v}`;
  refreshCapacityEstimate();
});

for (const el of [optAspect, optAnimation, optProfile, optEcc, optFps, optStructuredJson, senderText]) {
  el.addEventListener("input", refreshCapacityEstimate);
  el.addEventListener("change", refreshCapacityEstimate);
}
renderPaletteSwatches();

async function generateStandardQrComparison() {
  const text = senderText.value;
  qrCompareBox.classList.remove("hidden");
  qrCompareError.classList.add("hidden");
  qrCompareCanvas.classList.remove("hidden");

  if (!text.length) {
    qrCompareCanvas.classList.add("hidden");
    qrCompareError.textContent = "Enter some text in the input box first to generate a standard QR code.";
    qrCompareError.classList.remove("hidden");
    qrCompareMeta.textContent = "0 B";
    return;
  }

  const rawBytes = new TextEncoder().encode(text).length;
  const QR_MAX_BYTES_M = 2331;
  const QR_MAX_BYTES_L = 2953;

  if (rawBytes > QR_MAX_BYTES_L) {
    qrCompareCanvas.classList.add("hidden");
    const needed = Math.ceil(rawBytes / QR_MAX_BYTES_L);
    qrCompareMeta.textContent = `${formatBytes(rawBytes)} · Exceeds QR v40 limit`;
    qrCompareError.textContent = `Standard QR Code CANNOT hold ${formatBytes(rawBytes)}! Maximum capacity of QR Version 40 (177×177, ECC L) is 2.88 KB (${QR_MAX_BYTES_L} B) — you would need ${needed} separate QR codes. FoCode compresses & fits it easily!`;
    qrCompareError.classList.remove("hidden");
    return;
  }

  const eccLevel = rawBytes <= QR_MAX_BYTES_M ? "M" : "L";
  try {
    const qrData = QRCode.create(text, { errorCorrectionLevel: eccLevel });
    const modules = qrData.modules.size;
    const version = qrData.version;
    await QRCode.toCanvas(qrCompareCanvas, text, {
      errorCorrectionLevel: eccLevel,
      margin: 2,
      scale: modules > 100 ? 4 : 6,
      color: { dark: "#000000", light: "#ffffff" },
    });
    qrCompareMeta.textContent = `QR v${version} (${modules}×${modules}) · ${formatBytes(rawBytes)} · ECC ${eccLevel}`;
  } catch (err) {
    qrCompareCanvas.classList.add("hidden");
    qrCompareMeta.textContent = `${formatBytes(rawBytes)} · Error`;
    qrCompareError.textContent = `Standard QR failed: ${String(err)}`;
    qrCompareError.classList.remove("hidden");
  }
}

btnEncode.addEventListener("click", startBroadcast);
btnCompareQr.addEventListener("click", generateStandardQrComparison);
btnCloseQr.addEventListener("click", () => qrCompareBox.classList.add("hidden"));
btnStopAnim.addEventListener("click", () => {
  animPaused = !animPaused;
  btnStopAnim.textContent = animPaused ? "Resume Stream" : "Pause Stream";
});
btnFullscreen.addEventListener("click", () => {
  if (document.fullscreenElement) {
    document.exitFullscreen();
  } else {
    canvasWrap.requestFullscreen?.();
  }
});

btnStartCam.addEventListener("click", () => startCamera());
btnStopCam.addEventListener("click", () => stopCamera(false));
btnResetRx.addEventListener("click", resetReceiverSession);
rxCameraSelect.addEventListener("change", () => {
  if (scanLoopRunning) {
    startCamera(rxCameraSelect.value || undefined);
  }
});
rxResSelect.addEventListener("change", () => {
  if (scanLoopRunning) {
    startCamera(rxCameraSelect.value || undefined);
  }
});
rxSwapRb.addEventListener("change", () => {
  rxVideo.style.filter = rxSwapRb.checked ? "url(#swap-rb-filter)" : "none";
});
rxZoomSelect.addEventListener("change", () => {
  const track = mediaStream?.getVideoTracks()[0];
  if (track) applyCameraTrackTweaks(track);
});
rxEvSelect.addEventListener("change", () => {
  evLocked = rxEvSelect.value !== "auto";
  const track = mediaStream?.getVideoTracks()[0];
  if (track) applyCameraTrackTweaks(track);
});
optBrightness.addEventListener("input", () => {
  canvasWrap.style.filter = `brightness(${optBrightness.value}%)`;
});
canvasWrap.style.filter = `brightness(${optBrightness.value}%)`;
rxImageFile.addEventListener("change", () => {
  const f = rxImageFile.files?.[0];
  if (f) decodeUploadedImage(f);
});

async function bootstrap() {
  initShadcnUi();
  stageMeta.textContent = "Loading FoCode WASM module...";
  await initWasm();
  wasmReady = true;
  stageMeta.textContent = "WASM Ready";
  refreshCapacityEstimate();
  await pollGroundTruth();
  window.setInterval(pollGroundTruth, 2500);
}

bootstrap().catch((err) => {
  stageMeta.textContent = `WASM init failed: ${String(err)}`;
});
