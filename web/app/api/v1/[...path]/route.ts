// Forwards /api/v1/* to the API at the address in API_URL.
// API_URL is read on every request, so it is an ordinary runtime setting: change it and restart the container.
// (A next.config rewrite would freeze it into the image at build time.)

export const dynamic = "force-dynamic";

// Only these request headers reach the API: no host, hop-by-hop or other incidental headers.
const FORWARD = [
  "accept",
  "accept-language",
  "authorization",
  "content-type",
  "cookie",
  "idempotency-key",
  "origin",
  "user-agent",
  "x-forwarded-for",
  "x-forwarded-proto",
  // Given out by the load balancer; the same id is in the API's logs.
  "x-request-id",
];

// The body is re-framed by the runtime, and fetch() already decoded any compression.
const DROP_RESPONSE = ["content-encoding", "content-length", "transfer-encoding", "connection"];

// A little longer than the API gives its slowest requests (see `run` in guard.rs), so that its own answer comes first.
const PATIENCE = 185_000;

async function forward(req: Request): Promise<Response> {
  const base = (process.env.API_URL ?? "http://127.0.0.1:8080").replace(/\/+$/, "");
  const url = new URL(req.url);

  const headers = new Headers();
  for (const name of FORWARD) {
    const value = req.headers.get(name);
    if (value) headers.set(name, value);
  }
  // The API is next door: compressing here only to unpack it again would cost time, not save it.
  headers.set("accept-encoding", "identity");
  if (!headers.has("x-forwarded-proto")) headers.set("x-forwarded-proto", url.protocol.replace(":", ""));

  const hasBody = req.method !== "GET" && req.method !== "HEAD";
  // Until the answer starts. A long download may take as long as it needs.
  const late = new AbortController();
  const timer = setTimeout(() => late.abort(), PATIENCE);
  let upstream: Response;
  try {
    upstream = await fetch(`${base}${url.pathname}${url.search}`, {
      method: req.method,
      headers,
      body: hasBody ? req.body : undefined,
      // Streams uploads through instead of buffering them.
      ...(hasBody ? { duplex: "half" } : {}),
      // Hand sign-in redirects back to the browser rather than following them here.
      redirect: "manual",
      cache: "no-store",
      signal: AbortSignal.any([req.signal, late.signal]),
    } as RequestInit);
  } catch (e) {
    if (!req.signal.aborted) {
      console.error(JSON.stringify({
        message: late.signal.aborted ? "the API took too long" : "the API can't be reached",
        // Without the query, which can hold what someone searched for.
        path: url.pathname, method: req.method, request_id: headers.get("x-request-id"), error: String((e as Error)?.cause ?? e),
      }));
    }
    if (late.signal.aborted) {
      return Response.json({ error: { code: "timeout", message: "That took too long, so we stopped waiting. Please try again in a moment." } }, { status: 504 });
    }
    return Response.json({ error: { code: "bad_gateway", message: "The server can't be reached right now. Please try again shortly." } }, { status: 502 });
  } finally {
    clearTimeout(timer);
  }

  const out = new Headers();
  upstream.headers.forEach((value, name) => {
    if (name !== "set-cookie" && !DROP_RESPONSE.includes(name)) out.set(name, value);
  });
  // Several cookies can be set at once, and they must stay separate headers.
  for (const cookie of upstream.headers.getSetCookie()) out.append("set-cookie", cookie);

  return new Response(req.method === "HEAD" || upstream.status === 204 || upstream.status === 304 ? null : upstream.body, {
    status: upstream.status,
    statusText: upstream.statusText,
    headers: out,
  });
}

export { forward as GET, forward as POST, forward as PUT, forward as PATCH, forward as DELETE, forward as HEAD };
