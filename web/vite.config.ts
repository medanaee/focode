import { defineConfig, type Plugin } from "vite";
import basicSsl from "@vitejs/plugin-basic-ssl";
import type { IncomingMessage, ServerResponse } from "node:http";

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
    timestamp: number;
  } | null;
}

function readJsonBody(req: IncomingMessage): Promise<unknown> {
  return new Promise((resolve, reject) => {
    const chunks: Buffer[] = [];
    req.on("data", (chunk: Buffer) => chunks.push(chunk));
    req.on("end", () => {
      try {
        const text = Buffer.concat(chunks).toString("utf8");
        resolve(text ? JSON.parse(text) : {});
      } catch (err) {
        reject(err);
      }
    });
    req.on("error", reject);
  });
}

function sendJson(res: ServerResponse, status: number, body: unknown) {
  res.statusCode = status;
  res.setHeader("Content-Type", "application/json");
  res.setHeader("Cache-Control", "no-store");
  res.end(JSON.stringify(body));
}

/**
 * Shared LAN Ground-Truth Middleware:
 * Allows the Sender device (e.g. laptop) to register the exact BLAKE3 hash & metadata
 * of the active optical transmission, and lets the Receiver device (e.g. phone)
 * automatically verify 100% bit-exact optical recovery against the server's ground truth.
 */
function groundTruthPlugin(): Plugin {
  let activeSession: GroundTruthSession | null = null;

  return {
    name: "focode-ground-truth-api",
    configureServer(server) {
      server.middlewares.use(async (req, res, next) => {
        const url = req.url?.split("?")[0];
        if (!url?.startsWith("/api/session")) {
          return next();
        }

        if (req.method === "GET" && url === "/api/session") {
          return sendJson(res, 200, { session: activeSession });
        }

        if (req.method === "POST" && url === "/api/session") {
          try {
            const data = (await readJsonBody(req)) as Partial<GroundTruthSession>;
            activeSession = {
              sessionId: data.sessionId ?? crypto.randomUUID(),
              mode: data.mode ?? "COLOR_STATIC",
              mediaType: data.mediaType ?? "text",
              filename: data.filename ?? null,
              mimeType: data.mimeType ?? "text/plain",
              rawBytes: data.rawBytes ?? 0,
              encodedBytes: data.encodedBytes ?? 0,
              blake3Hex: data.blake3Hex ?? "",
              isEnvelope: Boolean(data.isEnvelope),
              structuredJson: Boolean(data.structuredJson),
              timestamp: Date.now(),
              lastVerification: null,
            };
            return sendJson(res, 200, { ok: true, session: activeSession });
          } catch (err) {
            return sendJson(res, 400, { error: String(err) });
          }
        }

        if (req.method === "POST" && url === "/api/session/verify") {
          try {
            const report = (await readJsonBody(req)) as {
              decodedBlake3Hex: string;
              decodedBytes: number;
              elapsedMs: number;
              effectiveKbps: number;
              framesAccepted: number;
              rsCorrected: number;
              erasuresUsed: number;
            };
            const verified =
              activeSession !== null &&
              activeSession.blake3Hex.length > 0 &&
              activeSession.blake3Hex === report.decodedBlake3Hex &&
              activeSession.encodedBytes === report.decodedBytes;

            if (activeSession) {
              activeSession.lastVerification = {
                verified,
                decodedBlake3Hex: report.decodedBlake3Hex,
                decodedBytes: report.decodedBytes,
                elapsedMs: report.elapsedMs,
                effectiveKbps: report.effectiveKbps,
                framesAccepted: report.framesAccepted,
                rsCorrected: report.rsCorrected,
                erasuresUsed: report.erasuresUsed,
                timestamp: Date.now(),
              };
            }
            return sendJson(res, 200, {
              ok: true,
              verified,
              expectedBlake3Hex: activeSession?.blake3Hex ?? null,
              expectedBytes: activeSession?.encodedBytes ?? null,
            });
          } catch (err) {
            return sendJson(res, 400, { error: String(err) });
          }
        }

        next();
      });
    },
  };
}

export default defineConfig({
  plugins: [basicSsl(), groundTruthPlugin()],
  server: {
    host: "0.0.0.0",
    port: 5173,
    https: true,
    headers: {
      "Cache-Control": "no-store",
    },
  },
  optimizeDeps: {
    exclude: ["focode-wasm"],
  },
});
