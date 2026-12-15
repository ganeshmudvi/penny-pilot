# Penny Pilot web

The browser app for Penny Pilot: a mobile-first PWA (Next.js 16, React 19, Tailwind v4) for personal and household finance. It is a pure client for the Rust API in `../api`; the Next.js server only serves the UI and proxies API calls.

## Develop

```bash
npm install
npm run dev      # http://localhost:3000
npm run lint
npx tsc --noEmit
```

Requires Node 22 or newer.

## How it talks to the API

Requests to `/api/v1/*` are rewritten to the API server, so session cookies stay first-party. The target comes from the `API_URL` environment variable (default `http://127.0.0.1:8080`).

Rewrites are resolved at build time, so `API_URL` must be set when running `npm run build` (in Docker it is a build argument), not just when starting the server.

`DEV_ORIGINS` (comma-separated hostnames) lets you open the dev server from a phone on your network.

## Build

```bash
npm run build    # standalone output for the Docker image
npm start
```
