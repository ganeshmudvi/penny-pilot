// Loaded before Next.js (`node --import ./preload.mjs server.js`) to wrap its HTTP server with two things it doesn't do.
//
// 1. Who is calling. Next passes on X-Forwarded-For exactly as the browser sent it, so anyone could claim any address and
//    slip past the sign-in limits. The address that really connected is added at the end, where only this server writes.
//
// 2. Brotli for everything the web server sends as text: pages, scripts, styles and the API answers it passes on.
//    Next only speaks gzip, which browsers that don't ask for Brotli still get.
import http from "node:http";
import { brotliCompress, constants, createBrotliCompress } from "node:zlib";

const TEXT = /^(?:text\/|application\/(?:json|javascript|manifest\+json|xml|yaml|x-javascript)|image\/svg\+xml|[^;]*\+(?:json|xml))/i;
// Below this the saving is smaller than the overhead.
const MIN_BYTES = 1024;
// Of 0 to 11: quick enough to do while someone waits.
const QUALITY = 5;
// Scripts and styles never change under the same name. After the first request each is squeezed once more at the highest
// setting, off to the side, and later visitors get that copy: about 15% smaller than gzip.
const FOREVER = /^\/_next\/static\/[^?]+\.(?:js|css)$/;
const best = new Map();
let squeezing = Promise.resolve();

function params(quality, size) {
  return {
    [constants.BROTLI_PARAM_MODE]: constants.BROTLI_MODE_TEXT,
    [constants.BROTLI_PARAM_QUALITY]: quality,
    [constants.BROTLI_PARAM_SIZE_HINT]: size,
  };
}

/** One file at a time, so a restart doesn't keep every core busy. */
function squeeze(url, chunks) {
  best.set(url, null);
  const whole = Buffer.concat(chunks);
  squeezing = squeezing.then(() => new Promise((done) => {
    brotliCompress(whole, { params: params(11, whole.length) }, (err, out) => {
      if (!err) best.set(url, out);
      done();
    });
  }));
}

/** Whether the browser lists br without refusing it ("br;q=0"). */
export function acceptsBrotli(header) {
  return String(header ?? "").split(",").some((part) => {
    const [name, ...params] = part.trim().toLowerCase().split(";").map((s) => s.trim());
    return name === "br" && !params.some((p) => /^q=0(?:\.0*)?$/.test(p));
  });
}

function shouldCompress(res, knownSize) {
  if (res.statusCode < 200 || [204, 206, 304].includes(res.statusCode)) return false;
  if (res.hasHeader("content-encoding") || res.hasHeader("content-range")) return false;
  if (/no-transform/i.test(String(res.getHeader("cache-control") ?? ""))) return false;
  if (!TEXT.test(String(res.getHeader("content-type") ?? ""))) return false;
  const size = Number(res.getHeader("content-length") ?? knownSize ?? Infinity);
  return size >= MIN_BYTES;
}

function wrap(req, res) {
  // Next must not gzip what is about to be compressed here.
  req.headers["accept-encoding"] = "identity";
  const writeHead = res.writeHead.bind(res);
  const write = res.write.bind(res);
  const end = res.end.bind(res);
  let br = null;
  let ready = null;
  let keep = null;
  let decided = false;

  function decide(knownSize) {
    decided = true;
    if (!shouldCompress(res, knownSize)) return;
    const size = Number(res.getHeader("content-length") ?? knownSize ?? 0);
    res.removeHeader("content-length");
    res.removeHeader("accept-ranges");
    res.setHeader("Content-Encoding", "br");
    const vary = [res.getHeader("vary") ?? []].flat().join(", ");
    if (!/(?:^|,)\s*(?:accept-encoding|\*)\s*(?:,|$)/i.test(vary)) res.setHeader("Vary", vary ? `${vary}, Accept-Encoding` : "Accept-Encoding");
    // A strong tag promises identical bytes, which these no longer are.
    const etag = res.getHeader("etag");
    if (typeof etag === "string" && !etag.startsWith("W/")) res.setHeader("ETag", `W/${etag}`);

    if (res.statusCode === 200 && req.method === "GET" && FOREVER.test(req.url)) {
      ready = best.get(req.url) ?? null;
      if (ready) return void res.setHeader("Content-Length", ready.length);
      if (!best.has(req.url)) keep = [];
    }
    br = createBrotliCompress({ params: params(QUALITY, size) });

    br.on("data", (chunk) => { if (!write(chunk)) br.pause(); });
    res.on("drain", () => br.resume());
    br.on("drain", () => res.emit("drain"));
    br.on("end", () => end());
    br.on("error", (e) => res.destroy(e));
    res.on("close", () => br.destroy());
  }

  res.writeHead = (status, ...rest) => {
    if (decided) return writeHead(status, ...rest);
    res.statusCode = status;
    if (typeof rest[0] === "string") res.statusMessage = rest.shift();
    const headers = rest[0];
    if (Array.isArray(headers)) {
      const flat = headers.flat();
      const byName = new Map();
      for (let i = 0; i < flat.length; i += 2) byName.set(flat[i], [...(byName.get(flat[i]) ?? []), flat[i + 1]]);
      byName.forEach((v, k) => res.setHeader(k, v.length > 1 ? v : v[0]));
    } else if (headers) {
      for (const [k, v] of Object.entries(headers)) if (v !== undefined) res.setHeader(k, v);
    }
    decide();
    return writeHead(res.statusCode);
  };
  res.write = (chunk, encoding, cb) => {
    if (!decided && !res.headersSent) decide();
    if (ready) {
      // The finished copy goes out at the end; the original isn't needed.
      const done = typeof encoding === "function" ? encoding : cb;
      if (done) process.nextTick(done);
      return true;
    }
    if (!br) return write(chunk, encoding, cb);
    keep?.push(Buffer.from(chunk, typeof encoding === "string" ? encoding : undefined));
    return br.write(chunk, encoding, cb);
  };
  res.end = (chunk, encoding, cb) => {
    if (typeof chunk === "function") [chunk, encoding, cb] = [undefined, undefined, chunk];
    else if (typeof encoding === "function") [encoding, cb] = [undefined, encoding];
    if (!decided && !res.headersSent) decide(chunk == null ? 0 : Buffer.byteLength(chunk, encoding));
    if (ready) return end(ready, cb);
    if (!br) return end(chunk, encoding, cb);
    if (keep) {
      if (chunk != null) keep.push(Buffer.from(chunk, encoding));
      if (!best.has(req.url)) squeeze(req.url, keep);
    }
    if (cb) res.once("finish", cb);
    if (chunk == null) br.end(); else br.end(chunk, encoding);
    return res;
  };
}

const createServer = http.createServer;
http.createServer = (...args) => {
  const listener = args.pop();
  if (typeof listener !== "function") return createServer(...args, listener);
  return createServer(...args, (req, res) => {
    req.headers["x-forwarded-for"] = [req.headers["x-forwarded-for"], req.socket.remoteAddress].filter(Boolean).join(", ");
    if (req.method !== "HEAD" && acceptsBrotli(req.headers["accept-encoding"])) wrap(req, res);
    return listener(req, res);
  });
};
