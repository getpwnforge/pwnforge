# syntax=docker/dockerfile:1

FROM node:24-alpine AS dev
ARG UID=1000
ARG GID=1000
RUN corepack enable
RUN deluser node 2>/dev/null || true \
    && delgroup node 2>/dev/null || true \
    && (addgroup -g "${GID}" node 2>/dev/null || true) \
    && (adduser -D -u "${UID}" -G node node 2>/dev/null || true) \
    && mkdir -p /app/node_modules \
    && chown -R "${UID}":"${GID}" /app
WORKDIR /app
USER "${UID}":"${GID}"

FROM node:24-alpine AS build
WORKDIR /app
COPY package.json pnpm-lock.yaml pnpm-workspace.yaml ./
RUN corepack enable && pnpm install --frozen-lockfile --ignore-scripts
COPY . .
RUN pnpm build

FROM nginxinc/nginx-unprivileged:1.31-alpine AS runtime
COPY --from=build /app/dist /usr/share/nginx/html
# nginx.main.conf replaces the base image's nginx.conf, whose tag moves: a
# change there would go unnoticed. nginx.base.conf is that file, untouched, as
# it was when ours was written; the build stops when the two no longer match.
RUN --mount=type=bind,source=nginx.base.conf,target=/tmp/nginx.base.conf \
    diff -u /tmp/nginx.base.conf /etc/nginx/nginx.conf \
    || { echo "The base image changed its nginx.conf. Carry the change into nginx.main.conf if it matters, then update nginx.base.conf."; exit 1; }
COPY nginx.main.conf /etc/nginx/nginx.conf
COPY nginx.conf /etc/nginx/conf.d/default.conf
# Run by the base image before nginx, which skips it if it is not executable.
COPY --chmod=755 40-trusted-proxies.sh /docker-entrypoint.d/40-trusted-proxies.sh
EXPOSE 8080
