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

Requests to `/api/v1/*` are forwarded by a route handler (`app/api/v1/[...path]/route.ts`) to the API server, so session cookies stay first-party. The target comes from the `API_URL` environment variable (default `http://127.0.0.1:8080`). It is read on every request, so it is an ordinary runtime setting: change it and restart, with no rebuild. The same image works anywhere.

`DEV_ORIGINS` (comma-separated hostnames) lets you open the dev server from a phone on your network.

## Build

```bash
npm run build    # standalone output for the Docker image
npm start
```
