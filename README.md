# FoCode — High-Capacity Multimodal 2D Optical Code System

**FoCode** is an open-source, high-density 2D optical data transmission system written in **Rust + WebAssembly**, with a CLI, synthetic optical stress-test suite, and a modern HTTPS Vite + TypeScript web app for live screen-to-camera transfers (single-frame **20–30+ KB** static codes and unlimited-size **RaptorQ** fountain video streams at **60–100+ KB/s** goodput).

## Highlights

- **3 Optical Modulation Engines**:
  - **TriSquare (5 Shapes × 2/3/4/5/6/8 Colors + Dark Anti-Bloom)**: Combines 5 high-contrast shapes (`■` Full Square + 4 rotated diagonal halves `◤ ◥ ◣ ◢`) with a pure-black `#000000` background and `1px` anti-bloom cell gaps — achieving **`4.00 bits/cell`** exact in 4-color mode (16 states) and **`5.00 bits/cell`** exact in 8-color single-cell mode (32 states, dropping the 4 darkest blue triangles).
  - **Dark Anti-Bloom Spatial (`SpatialDark`)**: Square cells on pure-black background with `1px` anti-bloom gaps and compact 2-cell quiet zones.
  - **Classic Spatial (`Spatial`)**: High-density square cells on white background with 2, 3, 4, 5, 6, or 8 colors plus custom user-selected palettes (zero hardcoded colors in the decoder).
- **Flexible Frame Geometry**: `1:1` Square, `16:9` Landscape (ideal for laptops/monitors), and `9:16` Portrait (ideal for phone screens).
- **Two-Layer Forward Error Correction (FEC)**:
  - **Intra-frame**: Pure-Rust Reed-Solomon over $\text{GF}(2^8)$ with per-block **Generalized Minimum Distance (GMD)** errors-and-erasures decoding, 2D spatial permutation, Round-Robin block interleaving, SplitMix64 scrambling, `frame_crc16`, and a hardened monochrome `RS(24, 8)` frame header.
  - **Inter-frame**: Systematic **RaptorQ (RFC 6330)** fountain coding — scan from any frame, drop arbitrary blurred/rolling-shutter frames, and recover 100% of the payload from any `K` to `K + 2` valid droplets (~1–2% overhead).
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
- `crates/focode-wasm` — WebAssembly bindings (`wasm-bindgen`) for static/animated encode & decode, diagnostics, and compact CBOR `MediaEnvelope` (`Text | Image | Video | Audio | File`)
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
