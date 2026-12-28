# syntax=docker/dockerfile:1
FROM node:22-bookworm-slim AS deps
WORKDIR /app
COPY package.json package-lock.json ./
RUN npm ci

FROM node:22-bookworm-slim AS build
WORKDIR /app
COPY --from=deps /app/node_modules ./node_modules
COPY . .
ENV NEXT_TELEMETRY_DISABLED=1
RUN npm run build

# Alpine's own Node.js is half the size of the official one. icu-data-full: dates and numbers in every language.
FROM alpine:3.22
RUN apk add --no-cache nodejs icu-data-full
WORKDIR /app
# API_URL (where /api/v1 is forwarded) is read at runtime: set it when starting the container.
ENV NODE_ENV=production NEXT_TELEMETRY_DISABLED=1 API_URL=http://api:8080 PORT=3000 HOSTNAME=0.0.0.0
RUN adduser -S -D -H -u 10001 app
COPY --from=build --chown=app /app/.next/standalone ./
COPY --from=build --chown=app /app/.next/static ./.next/static
COPY --from=build --chown=app /app/public ./public
COPY --from=build --chown=app /app/preload.mjs ./
USER app
EXPOSE 3000
CMD ["node", "--import", "./preload.mjs", "server.js"]
