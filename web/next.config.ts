import type { NextConfig } from "next";

// Names this build. The worker processes of a build inherit it, so the pages and /version carry the same one.
process.env.NEXT_PUBLIC_BUILD ??= Date.now().toString(36);

const nextConfig: NextConfig = {
  env: { NEXT_PUBLIC_BUILD: process.env.NEXT_PUBLIC_BUILD },
  // Self-contained server output for the Docker image.
  output: "standalone",
  // Nothing here resizes images, so leave out the library for it (27 MB).
  images: { unoptimized: true },
  outputFileTracingExcludes: { "next-server": ["node_modules/@img/**/*", "node_modules/sharp/**/*"] },
  // The app is fully client-driven (cookie-authenticated), so no cache components.
  cacheComponents: false,
  partialPrefetching: false,
  // /api/v1/* is forwarded to the Rust API by app/api/v1/[...path]/route.ts, which reads API_URL at runtime.
  // Dev only: let a phone or another computer on the local network load the dev server (hostnames/IPs, no port).
  allowedDevOrigins: ["192.168.*.*", "10.*.*.*", "172.*.*.*", "*.local", ...(process.env.DEV_ORIGINS?.split(",") ?? [])],
  async headers() {
    const dev = process.env.NODE_ENV === "development";
    // Shipped as Report-Only: Next.js emits inline bootstrap scripts whose content changes per page, so a strict
    // policy needs per-request nonces (which forces dynamic rendering for every page). This one blocks the
    // dangerous cases (plugins, foreign frames/forms/bases, remote connections) and can be promoted to enforcing
    // once it has run clean in the browser console.
    const csp = [
      "default-src 'self'",
      `script-src 'self' 'unsafe-inline'${dev ? " 'unsafe-eval'" : ""}`,
      "style-src 'self' 'unsafe-inline'",
      "img-src 'self' blob: data:",
      "font-src 'self' data:",
      `connect-src 'self'${dev ? " ws: wss:" : ""}`,
      "worker-src 'self'",
      "manifest-src 'self'",
      "object-src 'none'",
      "base-uri 'self'",
      "form-action 'self'",
      "frame-ancestors 'none'",
    ].join("; ");
    const common = [
      { key: "X-Frame-Options", value: "DENY" },
      { key: "X-Content-Type-Options", value: "nosniff" },
      { key: "Permissions-Policy", value: "camera=(), microphone=(), geolocation=()" },
      { key: "Strict-Transport-Security", value: "max-age=63072000; includeSubDomains" },
      { key: "Content-Security-Policy-Report-Only", value: csp },
    ];
    // Pages whose URL carries a one-time token must not leak it through the Referer header.
    const tokenPages = "login|reset-password|verify-email|disable-2fa";
    return [
      { source: `/((?!${tokenPages}).*)`, headers: [...common, { key: "Referrer-Policy", value: "strict-origin-when-cross-origin" }] },
      ...tokenPages.split("|").map((p) => ({ source: `/${p}`, headers: [...common, { key: "Referrer-Policy", value: "no-referrer" }] })),
    ];
  },
  turbopack: {
    rules: {
      "*.css": {
        loaders: ["@tailwindcss/turbopack"],
        as: "*.css",
      },
    },
  },
};

export default nextConfig;
