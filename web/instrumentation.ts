// Runs once when the web server starts. Traces go to an OpenTelemetry collector when OTEL_EXPORTER_OTLP_ENDPOINT is set,
// and carry on in the API, so one trace shows a request from here to the database.
import type { SpanProcessor } from "@opentelemetry/sdk-trace-base";
import type { Instrumentation } from "next";

/** Addresses can hold what someone searched for, or a sign-in token. Traces get them without the part after "?". */
const withoutQueries: SpanProcessor = {
  onStart() {},
  onEnd(span) {
    const attributes = span.attributes as Record<string, unknown>;
    for (const [name, value] of Object.entries(attributes)) {
      if (typeof value === "string" && value.includes("?")) attributes[name] = value.split("?")[0];
    }
    (span as { name: string }).name = span.name.split("?")[0];
  },
  async forceFlush() {},
  async shutdown() {},
};

export async function register() {
  if (process.env.NEXT_RUNTIME !== "nodejs" || !process.env.OTEL_EXPORTER_OTLP_ENDPOINT?.trim()) return;
  const { registerOTel } = await import("@vercel/otel");
  const api = (process.env.API_URL ?? "http://127.0.0.1:8080").replace(/\/+$/, "");
  registerOTel({
    spanProcessors: [withoutQueries, "auto"],
    // The API has its own name, and settings may be shared between the two.
    serviceName: process.env.OTEL_WEB_SERVICE_NAME?.trim() || "penny-pilot-web",
    instrumentationConfig: { fetch: { propagateContextUrls: [`${api}/`] } },
  });
}

/** An error while making a page: one line that a log collector can read, with the route rather than the address. */
export const onRequestError: Instrumentation.onRequestError = (error, request, context) => {
  const e = error as Error & { digest?: string };
  console.error(JSON.stringify({
    message: "request failed", error: e.message, digest: e.digest, method: request.method, route: context.routePath,
    request_id: request.headers["x-request-id"],
  }));
};
