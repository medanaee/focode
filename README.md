<p align="center">
  <img src="assets/logo-glass.png" alt="FoCode Logo" width="148" />
</p>

<h1 align="center">FoCode</h1>

<p align="center">
  <strong>High-Capacity Multimodal 2D Optical Code System in Rust + WebAssembly</strong><br />
  Sustained screen-to-camera goodput up to <strong>130 KB/s (~1,040 kbps / 1.04 Mbps)</strong> — plus <strong>20–30+ KB</strong> single-frame static codes
</p>

---

**FoCode** is an open-source, camera-grade 2D optical data transmission engine written in **Rust + WebAssembly**, paired with a CLI, a synthetic optical stress-test suite, and an HTTPS Vite + TypeScript web app for real-time laptop/monitor-to-phone/tablet transfers with **BLAKE3** bit-exact verification.

## Designed for a Wide Spectrum of Real-World Constraints

FoCode is not locked to a single fixed barcode format — it adapts across **static & animated transfers**, **3 modulation engines**, **6 color palettes (+ custom palettes)**, **3 aspect ratios**, and **3 ECC tiers** to fit everything from low-contrast B&W printouts to multi-megabyte high-speed screen-to-camera streams:

| Dimension | Supported Options | Best For |
|---|---|---|
| **Transfer Mode** | **Static** (single frame, 20–30+ KB) · **Animated** (unlimited size via RaptorQ fountain stream) | Offline config/key sharing vs. multi-MB file, image, audio & video streaming |
| **Modulation** | **TriSquare** (5 shapes + Dark Anti-Bloom) · **SpatialDark** (Dark Anti-Bloom squares) · **Spatial** (Classic white-background squares) | Maximum density on emissive displays (`TriSquare` / `SpatialDark`) vs. paper/e-ink (`Spatial`) |
| **Color Palettes** | **2, 3, 4, 5, 6, 8 colors** + **Custom user-selected palettes** (zero hardcoded colors in decoder) | B&W printers & harsh lighting (`2c`/`3c`), fastest camera lock (`4c`), maximum density (`6c`/`8c`) |
| **Aspect Ratios** | **1:1** Square · **16:9** Landscape · **9:16** Portrait | Full-bleed utilization of laptop/desktop monitors (`16:9`) and smartphones (`9:16`) |
| **ECC Levels** | **Low (15%)** · **Medium (25%)** · **High (35%)** | Peak throughput in clean conditions vs. heavy glare, blur, or low-end cameras |
| **Payload Packing** | **Raw Bytes** · **Structured JSON** (schema-aware CBOR + UUID/IP/Hex/Base64 compaction) · **Media Envelope** (`Text / Image / Video / Audio / File`) | Compressing V2Ray/Xray configs & JSON keys or transferring arbitrary binary media |

## Highlights

- **Up to 130 KB/s (~1,040 kbps / 1.04 Mbps) Optical Streaming**:
  - Powered by **TriSquare** modulation: 5 high-contrast shapes (`■` Full Square + 4 rotated diagonal halves `◤ ◥ ◣ ◢`) on a pure-black `#000000` background with `1px` anti-bloom cell gaps.
  - **`4.00 bits/cell`** exact in 4-color mode (16 states, zero multi-cell error amplification) and **`5.00 bits/cell`** exact in 8-color single-cell mode (32 states, omitting the 4 darkest blue triangles).
- **Two-Layer Forward Error Correction (FEC)**:
  - **Intra-frame**: Pure-Rust **Reed-Solomon over $\text{GF}(2^8)$** with per-block **Generalized Minimum Distance (GMD)** errors-and-erasures decoding, 2D spatial permutation, Round-Robin interleaving, SplitMix64 scrambling, `frame_crc16`, and a hardened monochrome `RS(24, 8)` frame header.
  - **Inter-frame**: Systematic **RaptorQ (RFC 6330)** fountain coding — start scanning at any moment, drop arbitrary blurred or rolling-shutter frames, and recover 100% of the payload from any `K` to `K + 2` valid droplets (~1–2% overhead).
- **Camera-Grade Vision Pipeline**:
  - Multi-threshold dark/light 4-corner finder detection with template scoring and plateau-centroid refinement.
  - Image-space radial lens distortion (`k1`) estimation + `S=24` internal alignment mesh tracked via **subpixel white-blob intensity-weighted centroids**.
  - Dynamic per-tile (`24×24`) **CIELAB** color calibration from the bottom reference strip and distributed local patches + **1-step EM triangle color self-calibration** to cancel camera PSF/ISP triangle desaturation.
- **Browser Web App (`web/`)**:
  - Multi-threaded **Web Worker Pool** (2–6 parallel WASM decoders) with zero-copy `Transferable` `ArrayBuffer` dispatch and sharpness-prioritized frame caching.
  - Up to **4K (2160p) / 1440p / 1080p60** camera capture, manual exposure/zoom, tablet Red↔Blue HAL swap fix, live **Debug Diagnostics HUD**, side-by-side **Standard QR comparison**, and automatic LAN **BLAKE3** ground-truth verification.

## Architecture

- `crates/focode-core` — Pure-Rust core library (compiles to native & `wasm32-unknown-unknown`):
  - `packing`, `compression` (adaptive Zstandard + shared dictionary + BLAKE3), `fountain` (RaptorQ RFC 6330), `ecc` (RS + GMD erasures), `layout`, `render`, `trisquare`, `vision`, `stress_test`
- `crates/focode-cli` — CLI (`encode`, `decode`, `train-dict`, `stress-test`)
- `crates/focode-wasm` — WebAssembly bindings (`wasm-bindgen`) for static/animated encode & decode, diagnostics, and compact CBOR `MediaEnvelope`
- `web/` — Vite + TypeScript HTTPS web lab (`@vitejs/plugin-basic-ssl`)

## Quick Start

### 1. Run Unit Tests & Optical Stress Test
```powershell
cargo test -p focode-core --release
cargo run --release -p focode-cli -- stress-test
```

### 2. CLI Usage
```powershell
# Encode a JSON config as a static 8-color code
cargo run --release -p focode-cli -- encode -i config.json -o out.png --colors 8 --static --profile phone --json

# Encode any file as an animated GIF stream (unlimited capacity)
cargo run --release -p focode-cli -- encode -i payload.bin -o stream.gif --colors 4 --animate --fps 10

# Decode a static image or animated GIF / folder
cargo run --release -p focode-cli -- decode -i out.png -o recovered.bin
```

### 3. Build WASM Plugin & Launch Live Web App
Requires `wasm-bindgen-cli` and the `wasm32-unknown-unknown` target (`rustup target add wasm32-unknown-unknown`).
```powershell
.\scripts\build-wasm.ps1
cd web
npm install
npm run dev
```
Open `https://<your-LAN-IP>:5173` on your laptop (**Sender**) and phone/tablet (**Receiver**), accept the local dev certificate, and scan live!

## License

MIT License — see [LICENSE](LICENSE).
