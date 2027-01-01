// Hub HTTP API client used by the plugin (global fetch works on desktop and
// mobile webviews). Token is only sent in the Authorization header, never
// logged or placed in URLs.
import type { Manifest, OpInput, PushResponse } from "./core-types";
import { hashBytes } from "./wasm";

export type FetchLike = (
  input: RequestInfo | URL,
  init?: RequestInit,
) => Promise<Response>;

export class ApiError extends Error {
  readonly status: number | undefined;
  readonly code: string | undefined;
  readonly offline: boolean;

  constructor(
    message: string,
    options: { status?: number; code?: string; offline?: boolean } = {},
  ) {
    super(message);
    this.name = "ApiError";
    this.status = options.status;
    this.code = options.code;
    this.offline = options.offline ?? false;
  }
}

export class VaultApi {
  private readonly baseUrl: string;
  private readonly vaultId: string;
  private readonly token: string;
  private readonly fetchImpl: FetchLike;

  constructor(
    serverUrl: string,
    vaultId: string,
    token: string,
    fetchImpl?: FetchLike,
  ) {
    this.baseUrl = serverUrl.trim().replace(/\/+$/, "");
    this.vaultId = vaultId;
    this.token = token;
    this.fetchImpl =
      fetchImpl ??
      ((input, init) => globalThis.fetch(input as RequestInfo, init));
  }

  private url(suffix: string): string {
    return `${this.baseUrl}/v1/vaults/${encodeURIComponent(this.vaultId)}/${suffix}`;
  }

  private headers(extra: Record<string, string> = {}): Record<string, string> {
    return {
      Authorization: `Bearer ${this.token}`,
      ...extra,
    };
  }

  private async send(url: string, init: RequestInit): Promise<Response> {
    const method = (init.method ?? "GET").toUpperCase();
    // POST /ops is only safe to send once here (the server de-dupes by
    // client_op_id, but a timed-out response could still arrive later).
    const attempts = method === "POST" ? 1 : 3;
    let lastErr: unknown;
    for (let attempt = 1; attempt <= attempts; attempt++) {
      const controller = new AbortController();
      const timer = setTimeout(() => controller.abort(), 15_000);
      try {
        return await this.fetchImpl(url, { ...init, signal: controller.signal });
      } catch (err) {
        lastErr = err;
        if (attempt < attempts) {
          await new Promise((resolve) => setTimeout(resolve, 300 * attempt));
        }
      } finally {
        clearTimeout(timer);
      }
    }
    const message =
      lastErr instanceof Error ? lastErr.message : String(lastErr);
    throw new ApiError(`network error: ${message}`, { offline: true });
  }

  private async readError(response: Response): Promise<ApiError> {
    let code = "http_error";
    let message = "";
    try {
      const text = await response.text();
      if (text) {
        try {
          const parsed = JSON.parse(text) as { error?: string; message?: string };
          code = parsed.error ?? code;
          message = parsed.message ?? "";
        } catch {
          message = text.slice(0, 200);
        }
      }
    } catch {
      // ignore body read failures; status/code are still useful
    }
    if (response.status === 401 || response.status === 403) {
      return new ApiError(
        `authentication failed (${response.status} ${code}${message ? `: ${message}` : ""})`,
        { status: response.status, code },
      );
    }
    return new ApiError(
      `server error (${response.status} ${code}${message ? `: ${message}` : ""})`,
      { status: response.status, code },
    );
  }

  async manifest(): Promise<Manifest> {
    const response = await this.send(this.url("manifest"), {
      method: "GET",
      headers: this.headers({ Accept: "application/json" }),
    });
    if (!response.ok) {
      throw await this.readError(response);
    }
    return (await response.json()) as Manifest;
  }

  async pushOps(ops: OpInput[]): Promise<PushResponse> {
    const response = await this.send(this.url("ops"), {
      method: "POST",
      headers: this.headers({
        "Content-Type": "application/json",
        Accept: "application/json",
      }),
      body: JSON.stringify({ ops }),
    });
    if (
      response.status !== 200 &&
      response.status !== 409 &&
      response.status !== 422
    ) {
      throw await this.readError(response);
    }
    return (await response.json()) as PushResponse;
  }

  async headBlob(hash: string): Promise<boolean> {
    const response = await this.send(this.url(`blobs/${hash}`), {
      method: "HEAD",
      headers: this.headers(),
    });
    if (response.status === 200) {
      return true;
    }
    if (response.status === 404) {
      return false;
    }
    throw await this.readError(response);
  }

  async putBlob(hash: string, bytes: Uint8Array): Promise<void> {
    const response = await this.send(this.url(`blobs/${hash}`), {
      method: "PUT",
      headers: this.headers({ "Content-Type": "application/octet-stream" }),
      body: bytes as unknown as BodyInit,
    });
    if (!response.ok) {
      throw await this.readError(response);
    }
  }

  async getBlob(hash: string): Promise<Uint8Array> {
    const response = await this.send(this.url(`blobs/${hash}`), {
      method: "GET",
      headers: this.headers(),
    });
    if (!response.ok) {
      throw await this.readError(response);
    }
    const bytes = new Uint8Array(await response.arrayBuffer());
    const actual = hashBytes(bytes);
    if (actual !== hash) {
      throw new ApiError(
        `downloaded blob hash mismatch: expected ${hash}, got ${actual}`,
      );
    }
    return bytes;
  }
}
