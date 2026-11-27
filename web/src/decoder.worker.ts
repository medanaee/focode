import initWasm, {
  decode_droplet_rgba,
  decode_static_rgba,
  diagnose_frame_rgba,
} from "./wasm/focode_wasm.js";

type WorkerRequest =
  | { type: "init" }
  | {
      type: "decode";
      id: number;
      rgba: ArrayBuffer;
      width: number;
      height: number;
      hint: { grid_size: number; aspect: string; lens_k1: number } | null;
      debug?: boolean;
    };

const workerSelf = self as unknown as {
  onmessage: ((ev: MessageEvent<WorkerRequest>) => void) | null;
  postMessage: (message: unknown, transfer?: Transferable[]) => void;
};

let ready = false;

workerSelf.onmessage = async (ev: MessageEvent<WorkerRequest>) => {
  const msg = ev.data;

  if (msg.type === "init") {
    try {
      await initWasm();
      ready = true;
      workerSelf.postMessage({ type: "ready" });
    } catch (err) {
      workerSelf.postMessage({ type: "error", error: String(err) });
    }
    return;
  }

  if (!ready || msg.type !== "decode") return;

  const t0 = performance.now();
  const bytes = new Uint8Array(msg.rgba);

  try {
    const droplet = decode_droplet_rgba(bytes, msg.width, msg.height, msg.hint);
    workerSelf.postMessage({
      type: "droplet",
      id: msg.id,
      decodeMs: performance.now() - t0,
      droplet,
    });
  } catch (err) {
    const errStr = String(err);
    // If frame is a static code, immediately decode as static on this worker!
    if (errStr.includes("static frame")) {
      try {
        const dec = decode_static_rgba(bytes, msg.width, msg.height) as {
          payload: number[] | Uint8Array;
          mode: string;
          rs_symbols_corrected: number;
          erasures_used: number;
        };
        const out = new Uint8Array(dec.payload);
        const payloadBuf = out.buffer.slice(out.byteOffset, out.byteOffset + out.byteLength);
        workerSelf.postMessage(
          {
            type: "static_completed",
            id: msg.id,
            mode: dec.mode,
            rsCorrected: dec.rs_symbols_corrected,
            erasuresUsed: dec.erasures_used,
            decodeMs: performance.now() - t0,
            payload: payloadBuf,
          },
          [payloadBuf]
        );
        return;
      } catch (staticErr) {
        workerSelf.postMessage({
          type: "rejected",
          id: msg.id,
          decodeMs: performance.now() - t0,
          error: String(staticErr),
        });
        return;
      }
    }

    let diagnostic: unknown = null;
    if (msg.debug) {
      try {
        diagnostic = diagnose_frame_rgba(bytes, msg.width, msg.height, msg.hint);
      } catch {
        // Ignore diagnostic failure
      }
    }

    workerSelf.postMessage({
      type: "rejected",
      id: msg.id,
      decodeMs: performance.now() - t0,
      error: errStr,
      diagnostic,
    });
  }
};
